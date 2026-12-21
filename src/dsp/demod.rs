//! Complete Analog & Baseband Demodulator Suite + Commercial FM Audio Enhancement Engine.
//!
//! Optimized with `fast_atan2`, coherent 19 kHz stereo pilot PLL (feeding 3x 57 kHz RDS!),
//! 19 kHz notch + 15 kHz brickwall audio filter, adaptive FM De-Hiss, Warmth/Presence EQ,
//! and soft broadcast audio limiter.

use rustfft::num_complex::Complex32;
use std::f32::consts::TAU;

use crate::config::DemodMode;
use crate::dsp::tone::{ToneDecoder, ToneDetectState, ToneSquelchMode};
use crate::dsp::{fast_atan2, Agc, Biquad, DcBlocker, OnePoleLpf};

pub const AUDIO_RATE: u32 = 48_000;
/// 240 kSPS = exact 5x 48 kHz audio AND exact 10x 24 kHz RDS baseband.
/// Provides full Carson bandwidth (+/- 110 kHz) so 57 kHz RDS sidebands are NEVER clipped during loud music!
pub const WFM_BASEBAND_RATE: u32 = 240_000;

#[derive(Debug, Clone)]
pub struct ChannelParams {
    pub tune_freq_hz: u64,
    pub mode: DemodMode,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub squelch_db: f32,
    pub deemphasis_us: f32, // 50us Europe, 75us Americas
    pub agc_enabled: bool,
    pub volume: f32,
    pub audio_gain_db: f32,  // 0..+24 dB digital audio boost
    pub voice_enhance: bool, // Toggleable Voice EQ / DMR De-Robotizer
    pub audio_comp: bool,    // Toggleable Broadcast Compressor / Soft Limiter
    pub nr_enabled: bool,
    // Commercial FM Broadcast Audio Enhancer settings
    pub fm_enhance: bool,
    pub fm_dehiss: bool,
    pub fm_bass_db: f32,
    pub fm_clarity_db: f32,
    // NFM Sub-audible Tone Squelch (CTCSS / DCS)
    pub tone_mode: String, // "off" | "ctcss" | "dcs"
    pub ctcss_hz: f32,
    pub dcs_code: u16,
    pub dcs_inverted: bool,
}

impl Default for ChannelParams {
    fn default() -> Self {
        let spec = DemodMode::Wfm.spec();
        Self {
            tune_freq_hz: 100_000_000,
            mode: DemodMode::Wfm,
            low_cut_hz: spec.default_low_cut,
            high_cut_hz: spec.default_high_cut,
            squelch_db: -120.0,
            deemphasis_us: 50.0,
            agc_enabled: true,
            volume: 0.75,
            audio_gain_db: 0.0,
            voice_enhance: true,
            audio_comp: true,
            nr_enabled: false,
            fm_enhance: true,
            fm_dehiss: true,
            fm_bass_db: 2.5,
            fm_clarity_db: 2.0,
            tone_mode: "off".to_string(),
            ctcss_hz: 88.5,
            dcs_code: 23,
            dcs_inverted: false,
        }
    }
}

pub struct DemodOutput {
    pub audio_pcm: Vec<i16>,
    pub audio_f32: Vec<f32>,
    pub wfm_mpx_192k: Vec<f32>,
    pub wfm_pilot_phases: Vec<f32>,
    pub s_meter_db: f32,
    pub squelch_open: bool,
    pub stereo_pilot: bool,
    pub pll_locked: bool,
    /// Out-of-band (> 5.5 kHz) FM discriminator hiss envelope (drops sharply when real RF carrier arrives!)
    pub fm_oob_noise: f32,
    /// True when CTCSS/DCS tone squelch matches (or tone squelch is off)
    pub tone_matched: bool,
}

pub struct Demodulator {
    prev_iq: Complex32,
    wfm_deemph: OnePoleLpf,
    wfm_audio_lpf1: Biquad,
    wfm_audio_lpf2: Biquad,
    wfm_pilot_notch: Biquad,
    wfm_decim_acc: f32,
    wfm_decim_cnt: u32,

    // 19 kHz Pilot Bandpass + Stereo Detector
    pilot_bpf: Biquad,
    pilot_phase: f32,
    pilot_freq: f32,
    pilot_i: f32,
    pilot_q: f32,
    stereo_detected: bool,

    // Commercial FM Audio Enhancer (at 48 kHz audio rate)
    fm_bass_eq: Biquad,
    fm_clarity_eq: Biquad,
    fm_dehiss_lpf: OnePoleLpf,
    fm_comp_env: f32,
    last_bass_db: f32,
    last_clarity_db: f32,

    nfm_deemph: OnePoleLpf,
    nfm_hpf1: Biquad,
    nfm_hpf2: Biquad,
    nfm_lpf1: Biquad,
    nfm_lpf2: Biquad,
    // Out-of-band FM discriminator noise sensor (5.5 kHz HPF) for adaptive de-hiss & anti-pumping!
    nfm_oob_hpf1: Biquad,
    nfm_oob_hpf2: Biquad,
    nfm_oob_noise_env: f32,
    nfm_voice_env: f32,
    nfm_dehiss_lpf: Biquad,
    nfm_dehiss_shelf: Biquad,
    // 2-band adaptive Wiener noise suppressor (core 300-1550 Hz + upper 1550-3000 Hz)
    nr_lo_lpf: Biquad,
    nr_lo_noise: f32,
    nr_hi_noise: f32,
    nr_hi_gain: f32,
    nr_lo_gain: f32,
    // Toggleable NFM / Comms Voice EQ + Compressor/Leveler (at 48 kHz)
    voice_warm_eq: Biquad,
    voice_clarity_eq: Biquad,
    voice_hiss_lpf: Biquad,
    audio_comp_env: f32,
    nfm_squelch_gain: f32,
    tone_decoder: ToneDecoder,
    last_tone_freq_hz: u64,
    last_tone_mode: DemodMode,
    am_dc: DcBlocker,
    agc: Agc,
    squelch_open: bool,

    // SAM 2nd-order PLL state
    sam_phase: f32,
    sam_freq: f32,
    sam_lock_avg: f32,

    last_deemph_us: f32,
}

impl Demodulator {
    pub fn new() -> Self {
        let rate_wfm = WFM_BASEBAND_RATE as f32;
        let rate_aud = AUDIO_RATE as f32;
        Self {
            prev_iq: Complex32::new(1.0, 0.0),
            wfm_deemph: OnePoleLpf::from_tau(rate_wfm, 50e-6),
            wfm_audio_lpf1: Biquad::lowpass(rate_wfm, 15_000.0, 0.707),
            wfm_audio_lpf2: Biquad::lowpass(rate_wfm, 15_000.0, 0.707),
            wfm_pilot_notch: Biquad::notch(rate_wfm, 19_000.0, 8.0),
            wfm_decim_acc: 0.0,
            wfm_decim_cnt: 0,

            pilot_bpf: Biquad::bandpass(rate_wfm, 19_000.0, 22.0),
            pilot_phase: 0.0,
            pilot_freq: TAU * 19_000.0 / rate_wfm,
            pilot_i: 0.0,
            pilot_q: 0.0,
            stereo_detected: false,

            fm_bass_eq: Biquad::low_shelf(rate_aud, 95.0, 2.5),
            fm_clarity_eq: Biquad::peaking_eq(rate_aud, 3_200.0, 1.1, 2.0),
            fm_dehiss_lpf: OnePoleLpf::from_cutoff(rate_aud, 7_500.0),
            fm_comp_env: 0.0,
            last_bass_db: 2.5,
            last_clarity_db: 2.0,

            nfm_deemph: OnePoleLpf::from_tau(rate_aud, 680e-6),
            // 4th-order Butterworth 300 Hz HPF (strips all CTCSS/DCS tones & low rumble)
            nfm_hpf1: Biquad::highpass(rate_aud, 300.0, 0.5412),
            nfm_hpf2: Biquad::highpass(rate_aud, 300.0, 1.3066),
            // 4th-order Butterworth 2.95 kHz LPF (-24 dB/oct brickwall kills parabolic FM f^2 hiss!)
            nfm_lpf1: Biquad::lowpass(rate_aud, 2_950.0, 0.5412),
            nfm_lpf2: Biquad::lowpass(rate_aud, 2_950.0, 1.3066),
            // Out-of-band FM hiss detector (> 5.5 kHz on raw discriminator, pure noise measure!)
            nfm_oob_hpf1: Biquad::highpass(rate_aud, 5_500.0, 0.707),
            nfm_oob_hpf2: Biquad::highpass(rate_aud, 5_500.0, 0.707),
            nfm_oob_noise_env: 0.0,
            nfm_voice_env: 0.0,
            // Adaptive De-Hiss soft filter engaged smoothly when FM hiss rises
            nfm_dehiss_lpf: Biquad::lowpass(rate_aud, 2_250.0, 0.707),
            nfm_dehiss_shelf: Biquad::peaking_eq(rate_aud, 2_550.0, 0.9, -5.5),
            // 2-band adaptive Wiener noise reducer (1550 Hz crossover)
            nr_lo_lpf: Biquad::lowpass(rate_aud, 1_550.0, 0.707),
            nr_lo_noise: 0.004,
            nr_hi_noise: 0.004,
            nr_hi_gain: 1.0,
            nr_lo_gain: 1.0,
            voice_warm_eq: Biquad::low_shelf(rate_aud, 260.0, 2.0),
            voice_clarity_eq: Biquad::peaking_eq(rate_aud, 1_450.0, 1.05, 1.8),
            voice_hiss_lpf: Biquad::lowpass(rate_aud, 2_750.0, 0.707),
            audio_comp_env: 0.10,
            nfm_squelch_gain: 1.0,
            tone_decoder: ToneDecoder::new(),
            last_tone_freq_hz: 0,
            last_tone_mode: DemodMode::Wfm,
            am_dc: DcBlocker::new(0.996),
            agc: Agc::new(rate_aud, 0.35, 8.0, 280.0, 40.0),
            squelch_open: true,

            sam_phase: 0.0,
            sam_freq: 0.0,
            sam_lock_avg: 0.0,

            last_deemph_us: 50.0,
        }
    }

    pub fn required_ddc_rate(mode: DemodMode) -> u32 {
        match mode {
            DemodMode::Wfm | DemodMode::Hdr | DemodMode::Meteor => WFM_BASEBAND_RATE,
            _ => AUDIO_RATE,
        }
    }

    pub fn take_tone_update(&mut self) -> Option<ToneDetectState> {
        self.tone_decoder.take_update()
    }

    pub fn demodulate(&mut self, iq: &[Complex32], params: &ChannelParams) -> DemodOutput {
        if iq.is_empty() {
            return DemodOutput {
                audio_pcm: Vec::new(),
                audio_f32: Vec::new(),
                wfm_mpx_192k: Vec::new(),
                wfm_pilot_phases: Vec::new(),
                s_meter_db: -120.0,
                squelch_open: false,
                stereo_pilot: false,
                pll_locked: false,
                fm_oob_noise: 0.35,
                tone_matched: true,
            };
        }

        if (params.deemphasis_us - self.last_deemph_us).abs() > 0.5 {
            self.last_deemph_us = params.deemphasis_us;
            self.wfm_deemph = OnePoleLpf::from_tau(
                WFM_BASEBAND_RATE as f32,
                (params.deemphasis_us * 1e-6).clamp(1e-6, 500e-6),
            );
        }

        if (params.fm_bass_db - self.last_bass_db).abs() > 0.1 {
            self.last_bass_db = params.fm_bass_db;
            self.fm_bass_eq = Biquad::low_shelf(AUDIO_RATE as f32, 95.0, params.fm_bass_db.clamp(-6.0, 9.0));
        }
        if (params.fm_clarity_db - self.last_clarity_db).abs() > 0.1 {
            self.last_clarity_db = params.fm_clarity_db;
            self.fm_clarity_eq = Biquad::peaking_eq(AUDIO_RATE as f32, 3_200.0, 1.1, params.fm_clarity_db.clamp(-6.0, 8.0));
        }

        // Measure channel power (S-meter in dBFS)
        let mut pwr_sum = 0.0f32;
        for c in iq {
            pwr_sum += c.re * c.re + c.im * c.im;
        }
        let avg_pwr = pwr_sum / iq.len() as f32;
        let s_meter_db = 10.0 * (avg_pwr + 1e-12).log10();

        if params.squelch_db <= -118.0 {
            self.squelch_open = true;
        } else if self.squelch_open {
            if s_meter_db < params.squelch_db - 2.0 {
                self.squelch_open = false;
            }
        } else if s_meter_db > params.squelch_db {
            self.squelch_open = true;
        }

        let mut audio_f32 = Vec::with_capacity(iq.len());
        let mut wfm_mpx_192k = Vec::new();
        let mut wfm_pilot_phases = Vec::new();
        let mut pll_locked = false;

        match params.mode {
            DemodMode::Wfm | DemodMode::Hdr => {
                wfm_mpx_192k.reserve(iq.len());
                wfm_pilot_phases.reserve(iq.len());
                let nominal_pilot = TAU * 19_000.0 / WFM_BASEBAND_RATE as f32;
                let pilot_min = TAU * 18_960.0 / WFM_BASEBAND_RATE as f32;
                let pilot_max = TAU * 19_040.0 / WFM_BASEBAND_RATE as f32;

                // Adaptive De-Hiss blend factor based on signal strength (0.0 = crystal strong, 1.0 = weak/noisy)
                let weak_blend = if params.fm_dehiss {
                    ((-28.0 - s_meter_db) / 28.0).clamp(0.0, 0.85)
                } else {
                    0.0
                };

                for &c in iq {
                    let prod = c * self.prev_iq.conj();
                    self.prev_iq = c;
                    let mpx = fast_atan2(prod.im, prod.re) * 0.42;
                    wfm_mpx_192k.push(mpx);
                    wfm_pilot_phases.push(self.pilot_phase);

                    // Bandpass-filtered 19 kHz stereo pilot detector
                    let p19 = self.pilot_bpf.process(mpx);
                    let (ps, pc) = self.pilot_phase.sin_cos();
                    let err_i = p19 * pc;
                    let err_q = p19 * ps;
                    self.pilot_i = self.pilot_i * 0.9990 + err_i * 0.0010;
                    self.pilot_q = self.pilot_q * 0.9990 + err_q * 0.0010;
                    let phase_err = -err_q * 0.05;
                    self.pilot_freq = (self.pilot_freq + phase_err * 0.0001).clamp(pilot_min, pilot_max);
                    self.pilot_phase = (self.pilot_phase + self.pilot_freq + phase_err * 0.02).rem_euclid(TAU);

                    // Clean audio path: 19 kHz notch -> 4th-order 15 kHz LPF -> 50us/75us de-emphasis
                    let notched = self.wfm_pilot_notch.process(mpx);
                    let lp = self.wfm_audio_lpf2.process(self.wfm_audio_lpf1.process(notched));
                    let de = self.wfm_deemph.process(lp);

                    self.wfm_decim_acc += de;
                    self.wfm_decim_cnt += 1;

                    if self.wfm_decim_cnt == 5 {
                        let mut sample = self.wfm_decim_acc * 0.20;
                        self.wfm_decim_acc = 0.0;
                        self.wfm_decim_cnt = 0;

                        // Commercial FM Audio Enhancer (EQ + Adaptive De-Hiss + Soft Broadcast Limiter)
                        if params.fm_dehiss && weak_blend > 0.05 {
                            let soft = self.fm_dehiss_lpf.process(sample);
                            sample = sample * (1.0 - weak_blend) + soft * weak_blend;
                        }
                        if params.fm_enhance {
                            sample = self.fm_bass_eq.process(sample);
                            sample = self.fm_clarity_eq.process(sample);
                            // Gentle broadcast leveler / soft limiter (rich punchy sound without clipping)
                            let mag = sample.abs();
                            let rate = if mag > self.fm_comp_env { 0.02 } else { 0.0008 };
                            self.fm_comp_env += rate * (mag - self.fm_comp_env);
                            let comp_gain = (0.42 / (self.fm_comp_env + 0.14)).clamp(0.45, 2.2);
                            sample = (sample * comp_gain).tanh();
                        }
                        audio_f32.push(sample);
                    }
                }

                let pilot_mag = (self.pilot_i * self.pilot_i + self.pilot_q * self.pilot_q).sqrt();
                self.stereo_detected = pilot_mag > 0.006;
                if !self.stereo_detected {
                    // Gently relax pilot PLL back to nominal 19 kHz when no stereo pilot present
                    self.pilot_freq = self.pilot_freq * 0.95 + nominal_pilot * 0.05;
                }
            }

            DemodMode::Fm
            | DemodMode::Aprs
            | DemodMode::Pocsag
            | DemodMode::Ais
            | DemodMode::NoaaApt
            | DemodMode::M17
            | DemodMode::Dmr
            | DemodMode::Ysf
            | DemodMode::DStar
            | DemodMode::P25
            | DemodMode::Nxdn
            | DemodMode::Ism433
            | DemodMode::Stqc => {
                let is_nfm_voice = matches!(params.mode, DemodMode::Fm | DemodMode::Ism433 | DemodMode::Stqc);
                if is_nfm_voice {
                    if self.last_tone_mode != DemodMode::Fm || self.last_tone_freq_hz != params.tune_freq_hz {
                        self.tone_decoder.reset();
                        self.last_tone_mode = DemodMode::Fm;
                        self.last_tone_freq_hz = params.tune_freq_hz;
                    }
                } else if self.last_tone_mode == DemodMode::Fm {
                    self.tone_decoder.reset();
                    self.last_tone_mode = params.mode;
                }
                for &c in iq {
                    let prod = c * self.prev_iq.conj();
                    self.prev_iq = c;
                    let raw = fast_atan2(prod.im, prod.re) * 0.55;
                    let sample = if is_nfm_voice {
                        // 1. Feed flat discriminator into CTCSS/DCS detector before stripping sub-audible tones
                        self.tone_decoder.process_sample_48k(if self.squelch_open { raw } else { 0.0 });
                        // 2. Measure out-of-band FM discriminator hiss (> 5.5 kHz — contains ZERO voice, PURE FM noise!)
                        let oob = self.nfm_oob_hpf2.process(self.nfm_oob_hpf1.process(raw)).abs();
                        self.nfm_oob_noise_env = self.nfm_oob_noise_env * 0.996 + oob * 0.004;
                        // 3. Clean 680us de-emphasis + 4th-order 300 Hz HPF + 4th-order 2.95 kHz brickwall LPF
                        // Gain 6.0x compensates 680us de-emphasis at 1 kHz so +/-1.5..2.5 kHz NFM stays loud & clear
                        let de = self.nfm_deemph.process(raw);
                        let hp = self.nfm_hpf2.process(self.nfm_hpf1.process(de));
                        let lp = self.nfm_lpf2.process(self.nfm_lpf1.process(hp));
                        let mut voice = lp * 6.0;
                        // Track voice RMS envelope
                        self.nfm_voice_env = self.nfm_voice_env * 0.997 + voice.abs() * 0.003;
                        // 4. Adaptive De-Hiss: when out-of-band FM hiss is elevated, gently tame 2.2-3.0 kHz sizzle!
                        let hiss_blend = ((self.nfm_oob_noise_env - 0.022) / 0.14).clamp(0.0, 0.90);
                        if hiss_blend > 0.04 {
                            let smooth = self.nfm_dehiss_shelf.process(self.nfm_dehiss_lpf.process(voice));
                            voice = voice * (1.0 - hiss_blend) + smooth * hiss_blend;
                        }
                        voice
                    } else {
                        raw
                    };
                    audio_f32.push(sample);
                }
            }

            DemodMode::Meteor => {
                // Wideband 240 kSPS FM monitor (5:1 decimated to 48 kSPS audio); full 240 kSPS IQ feeds LRPT decoder
                for &c in iq {
                    let prod = c * self.prev_iq.conj();
                    self.prev_iq = c;
                    let raw = fast_atan2(prod.im, prod.re) * 0.35;
                    self.wfm_decim_acc += raw;
                    self.wfm_decim_cnt += 1;
                    if self.wfm_decim_cnt == 5 {
                        audio_f32.push(self.wfm_decim_acc * 0.20);
                        self.wfm_decim_acc = 0.0;
                        self.wfm_decim_cnt = 0;
                    }
                }
            }

            DemodMode::Am | DemodMode::Adsb | DemodMode::Acars => {
                for &c in iq {
                    let env = (c.re * c.re + c.im * c.im).sqrt();
                    let mut s = self.am_dc.process(env);
                    if params.agc_enabled {
                        s = self.agc.process(s);
                    }
                    audio_f32.push(s);
                }
            }

            DemodMode::Sam => {
                let alpha = 0.035f32;
                let beta = 0.0004f32;
                for &c in iq {
                    let (s, co) = self.sam_phase.sin_cos();
                    let mix_re = c.re * co + c.im * s;
                    let mix_im = c.im * co - c.re * s;

                    let phase_err = fast_atan2(mix_im, mix_re.abs() + 1e-6);
                    self.sam_freq = (self.sam_freq + beta * phase_err).clamp(-0.15, 0.15);
                    self.sam_phase = (self.sam_phase + self.sam_freq + alpha * phase_err).rem_euclid(TAU);
                    self.sam_lock_avg = self.sam_lock_avg * 0.995 + (1.0 - phase_err.abs().min(1.0)) * 0.005;

                    let mut out = self.am_dc.process(mix_re);
                    if params.agc_enabled {
                        out = self.agc.process(out);
                    }
                    audio_f32.push(out);
                }
                pll_locked = self.sam_lock_avg > 0.72;
            }

            DemodMode::Sstv => {
                // Auto HF USB (< 30 MHz, e.g. 14.230 MHz) vs VHF/UHF NFM (>= 30 MHz, e.g. ISS 145.800 MHz)!
                if params.tune_freq_hz >= 30_000_000 {
                    for &c in iq {
                        let prod = c * self.prev_iq.conj();
                        self.prev_iq = c;
                        let raw = fast_atan2(prod.im, prod.re) * 0.55;
                        audio_f32.push(self.nfm_deemph.process(raw));
                    }
                } else {
                    for &c in iq {
                        let mut s = c.re * 2.5;
                        if params.agc_enabled {
                            s = self.agc.process(s);
                        }
                        audio_f32.push(s);
                    }
                }
            }

            DemodMode::Lsb
            | DemodMode::Usb
            | DemodMode::Cw
            | DemodMode::Data
            | DemodMode::Dig
            | DemodMode::Rtty
            | DemodMode::Psk31
            | DemodMode::Ft8
            | DemodMode::Ft4
            | DemodMode::Wspr
            | DemodMode::FreeDv
            | DemodMode::RadeL
            | DemodMode::RadeU
            | DemodMode::Drm
            | DemodMode::Tetra
            | DemodMode::Dab => {
                let use_agc = params.agc_enabled
                    && !matches!(
                        params.mode,
                        DemodMode::Data | DemodMode::Dig | DemodMode::Ft8 | DemodMode::Ft4 | DemodMode::Wspr
                    );
                for &c in iq {
                    let mut s = c.re * 2.5;
                    if use_agc {
                        s = self.agc.process(s);
                    }
                    audio_f32.push(s);
                }
            }
        }

        if params.mode != DemodMode::Fm && self.last_tone_mode == DemodMode::Fm {
            self.tone_decoder.reset();
            self.last_tone_mode = params.mode;
        }

        let tone_ok = if params.mode == DemodMode::Fm {
            let filter = ToneSquelchMode::from_params(
                &params.tone_mode,
                params.ctcss_hz,
                params.dcs_code,
                params.dcs_inverted,
            );
            self.tone_decoder.matches_squelch(&filter)
        } else {
            true
        };
        let effective_squelch_open = self.squelch_open && tone_ok;

        let mut audio_pcm = Vec::with_capacity(audio_f32.len());
        let vol = params.volume.clamp(0.0, 2.0);
        let boost_lin = 10.0f32.powf(params.audio_gain_db.clamp(0.0, 24.0) / 20.0);
        let is_comms_analog = matches!(
            params.mode,
            DemodMode::Fm | DemodMode::Ism433 | DemodMode::Stqc | DemodMode::Am | DemodMode::Sam | DemodMode::Lsb | DemodMode::Usb
        );

        let is_nfm = matches!(params.mode, DemodMode::Fm | DemodMode::Ism433 | DemodMode::Stqc);
        // Estimate instantaneous NFM speech quality (0.0 = pure static hiss, 1.0 = clean quiet carrier)
        // Used to prevent compressor noise-pumping and smoothly duck steady hiss between syllables!
        let nfm_clean_factor = if is_nfm {
            let ratio = self.nfm_voice_env / (self.nfm_oob_noise_env * 2.2 + 0.008);
            ((ratio - 0.38) / 1.10).clamp(0.0, 1.0)
        } else {
            1.0
        };
        // High-frequency FM noise-squelch soft ducking when channel has pure unsquelched white hiss (no carrier)
        let nfm_pure_noise_duck = if is_nfm && self.nfm_oob_noise_env > 0.16 {
            let excess = ((self.nfm_oob_noise_env - 0.16) / 0.28).clamp(0.0, 1.0);
            1.0 - excess * (1.0 - nfm_clean_factor) * 0.86
        } else {
            1.0
        };
        // OOB-guided in-band FM noise floor prediction (instantaneous, zero speech leakage!)
        let oob_lo_est = if is_nfm { self.nfm_oob_noise_env * 0.42 } else { 0.0 };
        let oob_hi_est = if is_nfm { self.nfm_oob_noise_env * 0.34 } else { 0.0 };

        for &s in &audio_f32 {
            // Click-free 4 ms squelch envelope ramp
            let sq_target = if effective_squelch_open { 1.0 } else { 0.0 };
            self.nfm_squelch_gain += (sq_target - self.nfm_squelch_gain) * 0.015;
            let mut out = s * self.nfm_squelch_gain;

            if self.nfm_squelch_gain > 0.001 {
                // 1. Toggleable Communications Voice Processor EQ (NFM / AM / SAM / SSB)
                if is_comms_analog && params.voice_enhance {
                    out = self.voice_warm_eq.process(out);
                    out = self.voice_clarity_eq.process(out);
                    out = self.voice_hiss_lpf.process(out);
                }

                // 2. OOB-guided 2-band adaptive Wiener hiss suppressor (gentle on noisy NFM, stronger when NR is ON!)
                if (is_nfm && self.nfm_oob_noise_env > 0.022) || params.nr_enabled {
                    let lo = self.nr_lo_lpf.process(out);
                    let hi = out - lo;
                    let lo_m = lo.abs();
                    let hi_m = hi.abs();
                    // Asymmetric minimum-statistics noise floor tracker (23x faster down than up)
                    if lo_m < self.nr_lo_noise {
                        self.nr_lo_noise += 0.008 * (lo_m - self.nr_lo_noise);
                    } else {
                        self.nr_lo_noise += 0.00035 * (lo_m - self.nr_lo_noise);
                    }
                    if hi_m < self.nr_hi_noise {
                        self.nr_hi_noise += 0.009 * (hi_m - self.nr_hi_noise);
                    } else {
                        self.nr_hi_noise += 0.00040 * (hi_m - self.nr_hi_noise);
                    }

                    // Upper band (1.55-3.0 kHz) carries most annoying FM hiss -> stronger Wiener suppression
                    let (lo_over, hi_over, floor_lo, floor_hi) = if params.nr_enabled {
                        (1.85f32, 2.60f32, 0.10f32, 0.04f32)
                    } else {
                        // Gentle always-on NFM de-hiss proportional to OOB FM hiss
                        let amt = ((self.nfm_oob_noise_env - 0.022) / 0.15).clamp(0.0, 1.0);
                        (1.10 + amt * 0.40, 1.25 + amt * 1.05, 1.0 - amt * 0.50, 1.0 - amt * 0.78)
                    };

                    let eff_lo_n = self.nr_lo_noise.max(oob_lo_est);
                    let eff_hi_n = self.nr_hi_noise.max(oob_hi_est);
                    let lo_p = lo_m * lo_m + 1e-8;
                    let hi_p = hi_m * hi_m + 1e-8;
                    let lo_np = (eff_lo_n * lo_over).powi(2);
                    let hi_np = (eff_hi_n * hi_over).powi(2);
                    let t_lo = ((lo_p - lo_np) / lo_p).clamp(floor_lo, 1.0);
                    let t_hi = ((hi_p - hi_np) / hi_p).clamp(floor_hi, 1.0);
                    self.nr_lo_gain += (t_lo - self.nr_lo_gain) * 0.015;
                    self.nr_hi_gain += (t_hi - self.nr_hi_gain) * 0.018;
                    out = lo * self.nr_lo_gain + hi * self.nr_hi_gain;
                }

                // Duck pure unsquelched white noise on NFM when no voice is present
                out *= nfm_pure_noise_duck;

                // 3. Digital Audio Gain Boost (0..+24 dB)
                if params.audio_gain_db > 0.05 {
                    out *= boost_lin;
                }

                // 4. Anti-Pumping Broadcast RMS Compressor / Leveler
                // Limits upward makeup gain when NFM channel is noisy/idle so background hiss NEVER pumps up!
                if is_comms_analog && params.audio_comp {
                    let mag = out.abs();
                    let rate = if mag > self.audio_comp_env { 0.0028 } else { 0.00010 };
                    self.audio_comp_env += rate * (mag - self.audio_comp_env);
                    let max_makeup = if is_nfm {
                        1.0 + 3.4 * nfm_clean_factor
                    } else {
                        4.4
                    };
                    let comp_gain = (0.36 / (self.audio_comp_env + 0.065)).clamp(0.45, max_makeup);
                    out = (out * comp_gain).tanh() * 0.92;
                } else if params.audio_gain_db > 0.05 {
                    out = (out * 0.95).tanh();
                }

                out *= vol;
            }

            let clamped = (out.clamp(-0.99, 0.99) * 32767.0) as i16;
            audio_pcm.push(clamped);
        }

        DemodOutput {
            audio_pcm,
            audio_f32,
            wfm_mpx_192k,
            wfm_pilot_phases,
            s_meter_db,
            squelch_open: effective_squelch_open,
            stereo_pilot: self.stereo_detected && matches!(params.mode, DemodMode::Wfm),
            pll_locked,
            fm_oob_noise: self.nfm_oob_noise_env,
            tone_matched: tone_ok,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_nfm_loudness_and_toggleable_audio_processors() {
        // Synthesize realistic narrowband FM (+/- 1.5 kHz dev @ 1 kHz audio tone, 48 kSPS)
        let make_nfm_iq = |dev_hz: f32, n: usize| -> Vec<Complex32> {
            let mut ph = 0.0f32;
            let mut iq = Vec::with_capacity(n);
            for i in 0..n {
                let t = i as f32 / AUDIO_RATE as f32;
                let inst_freq = dev_hz * (TAU * 1000.0 * t).sin();
                ph = (ph + TAU * inst_freq / AUDIO_RATE as f32).rem_euclid(TAU);
                iq.push(Complex32::new(ph.cos(), ph.sin()));
            }
            iq
        };

        // 1. Even with voice_enhance=false & audio_comp=false, +/-1.5 kHz NFM must be loud & clear!
        let iq_norm = make_nfm_iq(1_500.0, 9600);
        let mut p = ChannelParams::default();
        p.mode = DemodMode::Fm;
        p.volume = 1.0;
        p.audio_gain_db = 0.0;
        p.voice_enhance = false;
        p.audio_comp = false;
        let mut dem = Demodulator::new();
        let out_raw = dem.demodulate(&iq_norm, &p);
        let peak_raw = out_raw.audio_pcm[1000..].iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(
            peak_raw > 4000,
            "NFM raw audio still too quiet! peak={}",
            peak_raw
        );

        // 2. Very quiet NFM (+/- 300 Hz deviation): enabling audio_comp + +12 dB gain lifts it cleanly!
        let iq_quiet = make_nfm_iq(300.0, 14_400);
        let mut dem_off = Demodulator::new();
        let out_q_off = dem_off.demodulate(&iq_quiet, &p);
        let peak_q_off = out_q_off.audio_pcm[4000..].iter().map(|&x| x.abs()).max().unwrap_or(0);

        let mut p_proc = p.clone();
        p_proc.voice_enhance = true;
        p_proc.audio_comp = true;
        p_proc.audio_gain_db = 12.0;
        let mut dem_on = Demodulator::new();
        let out_q_on = dem_on.demodulate(&iq_quiet, &p_proc);
        let peak_q_on = out_q_on.audio_pcm[4000..].iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(
            peak_q_on > peak_q_off * 3,
            "Expected DSP processors + +12 dB gain to lift quiet NFM >= 3x (off={}, on={})",
            peak_q_off,
            peak_q_on
        );
    }

    #[test]
    fn test_nfm_hiss_suppression_and_anti_pumping() {
        // 1. Clean +/- 1.5 kHz NFM 1 kHz voice tone reference
        let mut ph = 0.0f32;
        let mut iq_clean = Vec::with_capacity(14_400);
        for i in 0..14_400 {
            let t = i as f32 / AUDIO_RATE as f32;
            let inst_freq = 1_500.0 * (TAU * 1000.0 * t).sin();
            ph = (ph + TAU * inst_freq / AUDIO_RATE as f32).rem_euclid(TAU);
            iq_clean.push(Complex32::new(ph.cos(), ph.sin()));
        }

        // 2. Pure FM discriminator noise (unsquelched weak/empty channel — deterministic LCG AWGN IQ)
        let mut seed = 0x1234_5678u32;
        let mut next_u = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0
        };
        let mut iq_noise = Vec::with_capacity(19_200);
        for _ in 0..19_200 {
            iq_noise.push(Complex32::new(next_u(), next_u()));
        }

        let rms = |pcm: &[i16]| -> f32 {
            let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
            (sum / pcm.len().max(1) as f64).sqrt() as f32
        };

        let mut p_base = ChannelParams::default();
        p_base.mode = DemodMode::Fm;
        p_base.volume = 1.0;
        p_base.squelch_db = -130.0; // force squelch open so we test pure NFM de-hiss & anti-pumping!
        p_base.audio_comp = false;
        p_base.nr_enabled = false;

        let mut dem_clean = Demodulator::new();
        let out_clean = dem_clean.demodulate(&iq_clean, &p_base);
        let rms_clean = rms(&out_clean.audio_pcm[4800..]);

        let mut dem_noise_raw = Demodulator::new();
        let out_noise_raw = dem_noise_raw.demodulate(&iq_noise, &p_base);
        let rms_noise_raw = rms(&out_noise_raw.audio_pcm[9600..]);

        // Pure FM hiss must be strongly suppressed compared to clean voice
        assert!(
            rms_noise_raw < rms_clean * 0.45,
            "NFM hiss too loud vs clean voice! rms_noise_raw={:.1}, rms_clean={:.1}",
            rms_noise_raw,
            rms_clean
        );

        // Enabling audio_comp must NOT pump pure hiss up by 3x-4x!
        let mut p_comp = p_base.clone();
        p_comp.audio_comp = true;
        let mut dem_noise_comp = Demodulator::new();
        let out_noise_comp = dem_noise_comp.demodulate(&iq_noise, &p_comp);
        let rms_noise_comp = rms(&out_noise_comp.audio_pcm[9600..]);
        assert!(
            rms_noise_comp < rms_noise_raw * 1.45,
            "Compressor pumped NFM hiss! raw={:.1}, comp={:.1}",
            rms_noise_raw,
            rms_noise_comp
        );

        // Enabling 2-band Wiener NR must reduce NFM hiss even further
        let mut p_nr = p_base.clone();
        p_nr.nr_enabled = true;
        let mut dem_noise_nr = Demodulator::new();
        let out_noise_nr = dem_noise_nr.demodulate(&iq_noise, &p_nr);
        let rms_noise_nr = rms(&out_noise_nr.audio_pcm[9600..]);
        assert!(
            rms_noise_nr < rms_noise_raw * 0.85,
            "2-band Wiener NR did not attenuate NFM hiss enough! raw={:.1}, nr={:.1}",
            rms_noise_raw,
            rms_noise_nr
        );
    }
}

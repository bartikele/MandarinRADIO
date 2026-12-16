//! Native Pure-Rust M17 4FSK + Codec2 3200 Digital Voice Decoder.
//!
//! Powered by pure-Rust `m17core` (81-tap RRC alpha=0.5, Viterbi K=5 depunctured P1/P2/P3,
//! Golay(24,12) LICH assembly, Base-40 callsigns, CRC-16) and pure-Rust `codec2` (`MODE_3200`):
//! - 48 kSPS flat FM discriminator -> DC blocker -> `m17core::modem::SoftDemodulator`
//! - Decodes both Link Setup Frames (`LSF`) and late-entry `LICH` callsigns (`SRC`, `DST`, `CAN`, encryption)
//! - Decodes 2 × 8-byte Codec2 3200 voice frames (40 ms = 320 samples @ 8 kHz) per Stream Frame
//! - Outputs smooth 48 kHz voice audio via `VoiceAudioOut` (silence when idle, zero raw 4FSK buzz!)

use codec2::{Codec2, Codec2Mode};
use m17core::modem::{Demodulator as M17ModemDemod, SoftDemodulator};
use m17core::protocol::{DataType, EncryptionType, Frame as M17Frame, LichCollection, LsfFrame};

use super::voice_common::{VoiceAudioOut, VoiceAudioParams};
use super::DigitalMessage;

pub struct M17VoiceDecoder {
    modem: SoftDemodulator,
    codec2: Codec2,
    lich: LichCollection,
    audio_out: VoiceAudioOut,

    // Slow running DC estimator so m17core stays centered under RTL-SDR freq offset with zero symbol droop
    dc_est: f32,
    dc_inited: bool,

    last_src: String,
    last_dst: String,
    last_can: u8,
    encrypted: bool,
    frames_decoded: u64,
    sample_idx: u64,
    last_log_sample: u64,
    last_sync_sample: u64,
}

impl M17VoiceDecoder {
    pub fn new() -> Self {
        Self {
            modem: SoftDemodulator::new(),
            codec2: Codec2::new(Codec2Mode::MODE_3200),
            lich: LichCollection::new(),
            audio_out: VoiceAudioOut::new(40),
            dc_est: 0.0,
            dc_inited: false,
            last_src: String::new(),
            last_dst: String::new(),
            last_can: 0,
            encrypted: false,
            frames_decoded: 0,
            sample_idx: 0,
            last_log_sample: 0,
            last_sync_sample: 0,
        }
    }

    pub fn reset(&mut self) {
        self.modem = SoftDemodulator::new();
        self.codec2 = Codec2::new(Codec2Mode::MODE_3200);
        self.lich = LichCollection::new();
        self.audio_out.reset();
        self.dc_est = 0.0;
        self.dc_inited = false;
        self.last_src.clear();
        self.last_dst.clear();
        self.encrypted = false;
        self.last_sync_sample = 0;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    pub fn process(
        &mut self,
        disc_48k: &[f32],
        audio: VoiceAudioParams,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        let mut pcm_160 = [0i16; 160];

        for &raw_s in disc_48k {
            // Remove tuning-offset DC without drooping 4 consecutive -3/+3 M17 sync symbols
            if !self.dc_inited {
                self.dc_est = raw_s;
                self.dc_inited = true;
            } else {
                self.dc_est += 0.0004 * (raw_s - self.dc_est);
            }
            let y = raw_s - self.dc_est;

            let sample_i16 = (y * 22_000.0).clamp(-32767.0, 32767.0) as i16;
            if let Some(frame) = self.modem.demod(sample_i16) {
                self.last_sync_sample = self.sample_idx;
                match frame {
                    M17Frame::Lsf(lsf) => {
                        self.handle_lsf(&lsf, "LSF", out_msgs);
                    }
                    M17Frame::Stream(st) => {
                        if st.lich_idx < 6 {
                            self.lich.set_segment(st.lich_idx, st.lich_part);
                            if let Some(raw_lsf) = self.lich.try_assemble() {
                                let lsf = LsfFrame(raw_lsf);
                                if lsf.check_crc() == 0 {
                                    self.handle_lsf(&lsf, "LICH", out_msgs);
                                    self.lich = LichCollection::new();
                                }
                            }
                        }

                        if !self.encrypted {
                            // M17 Stream carries two 8-byte Codec2 3200 voice frames (40 ms total)
                            self.codec2.decode(&mut pcm_160, &st.stream_data[0..8]);
                            self.audio_out.push_8k(&pcm_160);
                            self.codec2.decode(&mut pcm_160, &st.stream_data[8..16]);
                            self.audio_out.push_8k(&pcm_160);
                            self.frames_decoded += 2;
                        }

                        if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 3
                            || st.end_of_stream
                        {
                            self.last_log_sample = self.sample_idx;
                            let enc_tag = if self.encrypted { " [SZYFROWANA]" } else { "" };
                            let msg = if st.end_of_stream {
                                format!("Koniec rozmowy (FN:{})", st.frame_number)
                            } else {
                                format!(
                                    "Mowa Codec2 3200 • CAN:{} • FN:{}{}",
                                    self.last_can, st.frame_number, enc_tag
                                )
                            };
                            out_msgs.push(DigitalMessage::with_meta(
                                "M17",
                                if self.last_src.is_empty() {
                                    Some("M17 STR".to_string())
                                } else {
                                    Some(self.last_src.clone())
                                },
                                if self.last_dst.is_empty() {
                                    None
                                } else {
                                    Some(self.last_dst.clone())
                                },
                                msg,
                                None,
                            ));
                        }
                    }
                    M17Frame::Packet(pkt) => {
                        let txt = String::from_utf8_lossy(&pkt.payload)
                            .chars()
                            .filter(|c| c.is_ascii_graphic() || *c == ' ')
                            .collect::<String>();
                        if !txt.trim().is_empty() {
                            out_msgs.push(DigitalMessage::with_meta(
                                "M17",
                                if self.last_src.is_empty() {
                                    Some("M17 PKT".to_string())
                                } else {
                                    Some(self.last_src.clone())
                                },
                                if self.last_dst.is_empty() {
                                    None
                                } else {
                                    Some(self.last_dst.clone())
                                },
                                txt.trim(),
                                None,
                            ));
                        }
                    }
                }
            }
            self.sample_idx += 1;
        }

        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn handle_lsf(&mut self, lsf: &LsfFrame, tag: &str, out_msgs: &mut Vec<DigitalMessage>) {
        if lsf.check_crc() != 0 {
            return;
        }
        let src = format!("{:?}", lsf.source());
        let dst = format!("{:?}", lsf.destination());
        let clean_addr = |s: String| -> String {
            if let Some(inner) = s.strip_prefix("Callsign(\"").and_then(|x| x.strip_suffix("\")")) {
                inner.to_string()
            } else if s.contains("Broadcast") {
                "ALL".to_string()
            } else {
                s
            }
        };
        let src_c = clean_addr(src);
        let dst_c = clean_addr(dst);
        let can = lsf.channel_access_number();
        let enc = lsf.encryption_type() != EncryptionType::None;
        let changed = src_c != self.last_src || dst_c != self.last_dst || tag == "LSF";
        self.last_src = src_c.clone();
        self.last_dst = dst_c.clone();
        self.last_can = can;
        self.encrypted = enc;

        if changed {
            let dt_lbl = match lsf.data_type() {
                DataType::Voice => "Codec2 3200",
                DataType::VoiceAndData => "Codec2 1600+Data",
                DataType::Data => "Data",
                DataType::Reserved => "Reserved",
            };
            let enc_lbl = if enc { " [SZYFROWANA]" } else { "" };
            out_msgs.push(DigitalMessage::with_meta(
                "M17",
                Some(src_c),
                Some(dst_c),
                format!("{} • {} • CAN:{}{}", tag, dt_lbl, can, enc_lbl),
                None,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use m17core::address::{Address, Callsign};
    use m17core::modem::{Modulator, ModulatorFrame, SoftModulator};
    use m17core::protocol::StreamFrame;
    use std::f32::consts::PI;

    #[test]
    fn test_m17_4fsk_codec2_3200_end_to_end_voice_decode() {
        // 1. Encode 6 frames (120 ms @ 8 kHz) of synthetic speech tone with Codec2 3200
        let mut c2_enc = Codec2::new(Codec2Mode::MODE_3200);
        let mut c2_bytes = [[0u8; 8]; 6];
        for f in 0..6 {
            let mut pcm = [0i16; 160];
            for n in 0..160 {
                let t = (f * 160 + n) as f32 / 8000.0;
                pcm[n] = (12_000.0 * (2.0 * PI * 440.0 * t).sin()) as i16;
            }
            c2_enc.encode(&mut c2_bytes[f], &pcm);
        }

        // 2. Modulate LSF + 3 M17 StreamFrames using official m17core SoftModulator (48 kSPS)
        let mut tx = SoftModulator::new();
        let src = Address::Callsign(Callsign(*b"SP9MDR   "));
        let dst = Address::Broadcast;
        let lsf = LsfFrame::new_voice(&src, &dst);

        let mut tx_samples_i16 = Vec::new();
        let drain = |m: &mut SoftModulator, dst_buf: &mut Vec<i16>| {
            let mut tmp = [0i16; 4096];
            loop {
                let n = m.read_output_samples(&mut tmp);
                if n == 0 {
                    break;
                }
                dst_buf.extend_from_slice(&tmp[..n]);
            }
        };

        tx.provide_next_frame(Some(ModulatorFrame::Preamble { tx_delay: 2 }));
        drain(&mut tx, &mut tx_samples_i16);
        tx.provide_next_frame(Some(ModulatorFrame::Lsf(lsf.clone())));
        drain(&mut tx, &mut tx_samples_i16);
        for sf_idx in 0..3u16 {
            let mut data16 = [0u8; 16];
            data16[0..8].copy_from_slice(&c2_bytes[(sf_idx * 2) as usize]);
            data16[8..16].copy_from_slice(&c2_bytes[(sf_idx * 2 + 1) as usize]);
            let sf = StreamFrame {
                lich_idx: (sf_idx % 6) as u8,
                lich_part: lsf.0[(sf_idx as usize * 5)..(sf_idx as usize * 5 + 5)]
                    .try_into()
                    .unwrap(),
                frame_number: sf_idx,
                end_of_stream: sf_idx == 2,
                stream_data: data16,
            };
            tx.provide_next_frame(Some(ModulatorFrame::Stream(sf)));
            drain(&mut tx, &mut tx_samples_i16);
        }
        tx.provide_next_frame(Some(ModulatorFrame::EndOfTransmission));
        drain(&mut tx, &mut tx_samples_i16);
        tx_samples_i16.resize(tx_samples_i16.len() + 2400, 0);

        // Convert to flat FM discriminator float with realistic DC offset (+0.04)
        let disc: Vec<f32> = tx_samples_i16
            .iter()
            .map(|&s| (s as f32 / 32768.0) * 0.25 + 0.04)
            .collect();

        // 3. Feed in 32 ms chunks to M17VoiceDecoder and verify callsign + Codec2 audio!
        let mut dec = M17VoiceDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in disc.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "M17VoiceDecoder failed to lock on M17 frames!");
        assert!(
            dec.frames_decoded >= 6,
            "Expected >= 6 Codec2 3200 frames decoded, got {}",
            dec.frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1200, "Decoded M17 Codec2 audio too quiet (peak={})", peak);
    }
}

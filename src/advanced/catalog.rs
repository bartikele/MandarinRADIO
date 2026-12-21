//! Complete Advanced Mode Catalog — ALL 33 categories and ALL functions from `lista_wszystkich_funkcji.md`.
//!
//! Each entry declares:
//! - exact category & Polish description
//! - native Rust DSP engine (`AdvEngineKind`) + profile tag
//! - default RF center/tune frequency, mode, passband width, and sample rate hint
//! - companion external codec package id (if an optional CLI codec enhances it)
//! - rich typed configuration parameters (`AdvParamSpec`) exposed directly in the PC Advanced Mode UI

use serde::{Deserialize, Serialize};
use crate::config::DemodMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvEngineKind {
    Meter,
    Rfi,
    NavRadar,
    ScienceWeather,
    HfModes,
    CommsPaging,
    WidebandIot,
    CustomBuilder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvParamKind {
    Number { min: f64, max: f64, step: f64, unit: &'static str },
    Select { options: Vec<(&'static str, &'static str)> },
    Bool,
    Text { placeholder: &'static str },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvParamSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: AdvParamKind,
    pub default_val: serde_json::Value,
    pub help: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvCategoryInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub icon: &'static str,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvFeatureSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category_id: &'static str,
    pub category_name: &'static str,
    pub description: &'static str,
    pub engine: AdvEngineKind,
    pub profile: &'static str,
    pub default_freq_hz: u64,
    pub default_mode: DemodMode,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub sample_rate_hint: u32,
    /// True physical channel width of this RF standard in Hz (e.g. 8_000_000 for DVB-T2, 12_500 for DMR)
    pub native_bw_hz: u32,
    /// Optional human-readable warning when channel width (>2.56 MHz) or frequency (>1.766 GHz) exceeds RTL-SDR hardware limits
    pub hw_limit_note: Option<&'static str>,
    pub codec_id: Option<&'static str>,
    pub has_visual: bool,
    pub visual_kind: &'static str,
    pub params: Vec<AdvParamSpec>,
}

fn adjust_channel_profile(
    id: &'static str,
    profile: &'static str,
    freq: u64,
    lo: f32,
    hi: f32,
    sr: u32,
) -> (f32, f32, u32, u32, Option<&'static str>) {
    // True standard channel bandwidths + realistic RTL-SDR (max 2.56 MSPS / 1.766 GHz) operating profile
    let (new_lo, new_hi, new_sr, native_bw, bw_note): (f32, f32, u32, u32, Option<&'static str>) = match id {
        "tv_dvb" | "tv_auto" | "tv_dvbc" | "tv_dvbc2" | "tv_dvbnip" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            8_000_000,
            Some("Kanał natywny 8.0 MHz (DVB-T/T2/C) przekracza pasmo RTL-SDR (maks. 2.56 MHz). Dostępny jest podgląd wycinka widma/pilotów; pełne wideo DVB-T2 wymaga SDR ≥ 8 MHz lub natywnego tunera DVB."),
        ),
        "tv_atsc" | "tv_atsc3" | "tv_isdbt" | "tv_dvbsh" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            6_000_000,
            Some("Kanał natywny 6.0 MHz przekracza pasmo RTL-SDR (maks. 2.56 MHz). Dostępny jest podgląd wycinka widma i pilotów nośnej."),
        ),
        "tv_dvbs2" | "tv_isdbs" | "sat_himawari" | "sat_goes_grb" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            20_000_000,
            Some("Transponder satelitarny (10–30 MHz) przekracza pasmo RTL-SDR (maks. 2.56 MHz) — podgląd fragmentu widma/konstelacji."),
        ),
        "tv_analog" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            6_000_000,
            Some("Analogowy kanał TV PAL/NTSC ma 6–8 MHz (RTL-SDR: 2.56 MHz). Obraz dekodowany jest w niższej rozdzielczości B&W; fonię TV odbierzesz klikając +5.5 / +6.5 MHz w ramce monitora."),
        ),
        "tv_fpv_analog" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            16_000_000,
            Some("Analogowe FPV FM zajmuje ~16 MHz (RTL-SDR: 2.56 MHz), a pasmo 5.8 GHz wymaga konwertera w dół (głowica RTL-SDR pracuje do 1.766 GHz)."),
        ),
        "tv_isdbtsb" => (-220_000.0, 220_000.0, 2_048_000, 430_000, None),
        "net_wifi" | "net_espnow" | "rc_wfb_openhd" | "v2x_cv2x" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            20_000_000,
            Some("Kanał 10–20 MHz (2.4 / 5.8 GHz) przekracza pasmo (2.56 MHz) oraz zakres częstotliwości (1.766 GHz) standardowego RTL-SDR — wymagany konwerter lub szerokopasmowy SDR."),
        ),
        "cr_5g_nr" | "cr_cell_towers" => (
            -1_000_000.0,
            1_000_000.0,
            2_560_000,
            5_000_000,
            Some("Nośna LTE/5G (5–20 MHz) jest szersza niż 2.56 MHz RTL-SDR — tryb analizuje centralny blok PSS/SSS/SSB (~1.4–2.5 MHz)."),
        ),
        "tv_iptv" => (
            0.0,
            0.0,
            2_048_000,
            0,
            Some("Strumień internetowy (IPTV / HLS / M3U) — odtwarzacz pobiera publiczne kanały FTA przez internet i nie używa anteny ani głowicy RTL-SDR."),
        ),
        "sl_noaa_apt" => (-20_000.0, 20_000.0, 2_048_000, 40_000, None),
        "hi_sstv" => (200.0, 2_800.0, 2_048_000, 2_600, None),
        _ if profile == "lora" => (-62_500.0, 62_500.0, 2_048_000, 125_000, None),
        _ => {
            let bw = (hi - lo).abs().round().max(100.0) as u32;
            let note = if freq > 1_766_000_000 {
                Some("Częstotliwość > 1.766 GHz wykracza poza zakres głowicy R82xx w RTL-SDR (wymagany konwerter LNB/downconverter lub inny SDR).")
            } else {
                None
            };
            (lo, hi, sr, bw, note)
        }
    };
    (new_lo, new_hi, new_sr, native_bw, bw_note)
}

fn p_num(key: &'static str, label: &'static str, min: f64, max: f64, step: f64, unit: &'static str, def: f64, help: &'static str) -> AdvParamSpec {
    AdvParamSpec {
        key,
        label,
        kind: AdvParamKind::Number { min, max, step, unit },
        default_val: serde_json::json!(def),
        help,
    }
}

fn p_bool(key: &'static str, label: &'static str, def: bool, help: &'static str) -> AdvParamSpec {
    AdvParamSpec {
        key,
        label,
        kind: AdvParamKind::Bool,
        default_val: serde_json::json!(def),
        help,
    }
}

fn p_sel(key: &'static str, label: &'static str, options: Vec<(&'static str, &'static str)>, def: &'static str, help: &'static str) -> AdvParamSpec {
    AdvParamSpec {
        key,
        label,
        kind: AdvParamKind::Select { options },
        default_val: serde_json::json!(def),
        help,
    }
}

fn p_txt(key: &'static str, label: &'static str, placeholder: &'static str, def: &'static str, help: &'static str) -> AdvParamSpec {
    AdvParamSpec {
        key,
        label,
        kind: AdvParamKind::Text { placeholder },
        default_val: serde_json::json!(def),
        help,
    }
}

/// Generates deep, domain-accurate configuration controls for each engine & profile.
fn default_params_for(engine: AdvEngineKind, profile: &str) -> Vec<AdvParamSpec> {
    match engine {
        AdvEngineKind::Meter => {
            let mut v = vec![
                p_num("avg_ms", "Okno uśredniania", 50.0, 5000.0, 50.0, "ms", 350.0, "Czas integracji pomiaru (RMS / peak-hold)."),
                p_num("ref_level_db", "Poziom odniesienia / kalibracja", -60.0, 60.0, 0.5, "dB", 0.0, "Przesunięcie kalibracyjne miernika RF."),
                p_bool("peak_hold", "Zatrzymanie szczytu (Peak Hold)", true, "Zapamiętuje maksymalną wartość pomiaru."),
            ];
            match profile {
                "sinad" => {
                    v.push(p_num("tone_hz", "Ton testowy SINAD", 400.0, 3000.0, 10.0, "Hz", 1000.0, "Częstotliwość tonu referencyjnego wycinanego filtrem notch."));
                    v.push(p_sel("weighting", "Ważenie pasma audio", vec![("flat", "Płaskie (300–3400 Hz)"), ("ccitt", "CCITT / Psophometric"), ("cmsg", "C-Message")], "flat", "Krzywa ważenia szumu audio."));
                }
                "y_factor" => {
                    v.push(p_num("enr_db", "ENR źródła szumu", 0.0, 30.0, 0.1, "dB", 15.0, "Excess Noise Ratio kalibrowanego generatora szumu."));
                    v.push(p_sel("state", "Stan źródła szumu", vec![("cold", "COLD (Wyłączone)"), ("hot", "HOT (Włączone)")], "cold", "Przełącz między pomiarem COLD i HOT aby obliczyć współczynnik szumów NF."));
                }
                "fsk_analyser" => {
                    v.push(p_num("min_baud", "Min. prędkość (Bd)", 20.0, 10000.0, 10.0, "Bd", 45.0, "Dolna granica wyszukiwania prędkości symbolowej."));
                    v.push(p_num("max_baud", "Max. prędkość (Bd)", 100.0, 24000.0, 50.0, "Bd", 9600.0, "Górna granica wyszukiwania prędkości symbolowej."));
                }
                "afsk_tuner" => {
                    v.push(p_num("mark_hz", "Ton MARK", 500.0, 3500.0, 10.0, "Hz", 1200.0, "Częstotliwość tonu MARK (np. 1200 Hz dla APRS Bell 202)."));
                    v.push(p_num("space_hz", "Ton SPACE", 500.0, 3500.0, 10.0, "Hz", 2200.0, "Częstotliwość tonu SPACE (np. 2200 Hz dla APRS Bell 202)."));
                }
                "obw" => {
                    v.push(p_num("pct", "Procent mocy OBW", 90.0, 99.9, 0.5, "%", 99.0, "Standardowe ITU-R SM.328 99% zajętej szerokości pasma."));
                }
                "ptt_duty" => {
                    v.push(p_num("thresh_db", "Próg aktywności PTT", -115.0, -10.0, 1.0, "dB", -65.0, "Poziom sygnału uznawany za aktywną transmisję TX."));
                }
                "phase_noise" => {
                    v.push(p_sel("offset_hz", "Offset pomiaru", vec![("1000", "1 kHz"), ("5000", "5 kHz"), ("10000", "10 kHz"), ("20000", "20 kHz")], "10000", "Odległość od nośnej dla pomiaru szumu fazowego dBc/Hz."));
                }
                _ => {
                    v.push(p_num("target_mod_khz", "Maks. dewiacja / zakres", 1.0, 100.0, 0.5, "kHz", 5.0, "Nominalna dewiacja lub pasmo odniesienia miernika."));
                }
            }
            v
        }
        AdvEngineKind::Rfi => {
            let mut v = vec![
                p_num("threshold_db", "Próg detekcji ponad szum", 3.0, 40.0, 0.5, "dB", 10.0, "Minimalny zapas SNR dla wykrycia zakłócenia / nośnej / impulsu."),
                p_num("persist_sec", "Czas obserwacji / historii", 1.0, 300.0, 1.0, "s", 15.0, "Horyzont czasowy zliczania zajętości i trwałości zakłóceń."),
                p_sel("fft_window", "Okno widmowe FFT", vec![("hann", "Hann"), ("blackman", "Blackman-Harris"), ("flattop", "Flat-Top (amplituda)")], "hann", "Funkcja okna analizy widmowej."),
            ];
            if profile == "powerline" {
                v.push(p_sel("mains_hz", "Częstotliwość sieci AC", vec![("50", "50 Hz (Europa / Polska)"), ("60", "60 Hz (USA / Ameryka)")], "50", "Podstawowa częstotliwość sieci energetycznej (szuka harmonicznych 50/100 Hz)."));
            } else if profile == "hopper" {
                v.push(p_num("min_hop_khz", "Min. skok kanału", 10.0, 1000.0, 10.0, "kHz", 50.0, "Minimalna odległość między kolejnymi przeskokami FHSS."));
            } else if profile == "kurtosis" {
                v.push(p_num("sk_thresh", "Próg kurtozy widmowej", 1.2, 10.0, 0.1, "SK", 1.8, "Szum Gaussa ma SK ≈ 1.0; zakłócenia impulsowe RFI mają SK > 1.8."));
            }
            v
        }
        AdvEngineKind::NavRadar => {
            let mut v = vec![
                p_num("thresh_db", "Próg detekcji sygnału", 3.0, 35.0, 0.5, "dB", 8.0, "Czułość detektora impulsów / tonów / ramek."),
                p_bool("audio_monitor", "Odsłuch audio w tle", true, "Pozwala równocześnie słuchać toru audio podczas dekodowania."),
            ];
            match profile {
                "voice_inv" => {
                    v.push(p_num("inv_freq_hz", "Częstotliwość inwersji", 2000.0, 4200.0, 1.0, "Hz", 3023.0, "Częstotliwość lustra widma mowy (popularne: 2632, 2868, 3023, 3333, 3496 Hz)."));
                    v.push(p_bool("inv_enable", "Aktywny dekoder inwersji", true, "Przetwarza audio na żywo przez mikser odwracający widmo."));
                }
                "vor" => {
                    v.push(p_num("mag_var_deg", "Deklinacja / kalibracja fazy", -30.0, 30.0, 0.5, "°", 0.0, "Korekcja kąta odniesienia radiala VOR."));
                }
                "ils" => {
                    v.push(p_sel("ils_type", "Typ wiązki ILS", vec![("loc", "Localizer (kierunek L/R)"), ("gs", "Glide Slope (ścieżka U/D)")], "loc", "Wybierz interpretację różnicy głębokości modulacji 90/150 Hz (DDM)."));
                }
                "radar" | "ssr" | "dme" | "mode_s_up" => {
                    v.push(p_num("min_pw_us", "Min. szerokość impulsu", 0.4, 200.0, 0.2, "µs", 0.8, "Minimalny czas trwania impulsu radarowego."));
                    v.push(p_num("max_pri_ms", "Maks. okres PRI", 0.5, 50.0, 0.5, "ms", 15.0, "Maksymalny odstęp między impulsami (PRF = 1/PRI)."));
                }
                "wefax" => {
                    v.push(p_sel("lpm", "Prędkość (LPM)", vec![("120", "120 LPM (standard)"), ("60", "60 LPM"), ("240", "240 LPM")], "120", "Liczba linii faksymile pogodowego na minutę."));
                    v.push(p_sel("ioc", "Współczynnik IOC", vec![("576", "IOC 576 (standard)"), ("288", "IOC 288")], "576", "Index of Cooperation obrazu WEFAX."));
                }
                "tones" => {
                    v.push(p_sel("tone_std", "Standard tonów", vec![("all", "Wszystkie (CTCSS/DCS/DTMF/5-Tone)"), ("dtmf", "DTMF"), ("zvei", "ZVEI1 / 5-Tone"), ("ccir", "CCIR / EEA")], "all", "Aktywny zestaw dekoderów sygnalizacji tonowej."));
                }
                _ => {
                    v.push(p_sel("baud_rate", "Prędkość transmisji", vec![("auto", "Auto"), ("100", "100 Bd"), ("200", "200 Bd"), ("1200", "1200 Bd"), ("9600", "9600 Bd")], "auto", "Prędkość bitowa dekodera nawigacyjnego / morskiego."));
                }
            }
            v
        }
        AdvEngineKind::ScienceWeather => {
            let mut v = vec![
                p_num("integration_ms", "Czas całkowania", 50.0, 10000.0, 50.0, "ms", 500.0, "Stała czasowa wygładzania wykresu mocy / rezonansu."),
                p_num("alert_db", "Próg zdarzenia / rozbłysku", 2.0, 30.0, 0.5, "dB", 6.0, "Skok sygnału powyżej tła rejestrowany jako zdarzenie."),
            ];
            match profile {
                "pulsar" => {
                    v.push(p_num("period_ms", "Okres pulsara P0", 1.5, 5000.0, 0.01, "ms", 714.52, "Okres obrotu pulsara (np. B0329+54 = 714.52 ms, Vela = 89.33 ms)."));
                    v.push(p_num("bins", "Liczba przedziałów fazy", 16.0, 256.0, 16.0, "bin", 64.0, "Rozdzielczość profilu składania epok (epoch folding)."));
                }
                "radiosonde" | "horus" => {
                    v.push(p_sel("sonde_type", "Typ sondy / balonu", vec![("auto", "Auto (RS41 / DFM / M10 / M20 / Horus)"), ("rs41", "Vaisala RS41 (4800 GFSK)"), ("dfm", "Graw DFM09/17 (2500 FSK)"), ("m10", "Meteomodem M10/M20 (9600)"), ("horus", "Horus Binary 4FSK (100 Bd)")], "auto", "Wybierz profil demodulatora sondy meteorologicznej."));
                    v.push(p_bool("map_plot", "Nanosić pozycję na Mapę", true, "Automatycznie wyświetla odebrane współrzędne sondy na mapie."));
                }
                "time_signal" | "eczas" => {
                    v.push(p_sel("time_std", "Standard sygnału czasu", vec![("auto", "Auto (wg częstotliwości)"), ("eczas", "e-Czas 225 kHz (Polska PR1)"), ("dcf77", "DCF77 77.5 kHz (Niemcy)"), ("msf", "MSF 60 kHz (UK)"), ("wwvb", "WWVB 60 kHz (USA)")], "auto", "Protokół znaczników czasu VLF/LF."));
                }
                "schumann" => {
                    v.push(p_num("max_elf_hz", "Górny zakres ELF", 20.0, 100.0, 5.0, "Hz", 50.0, "Maksymalna częstotliwość widma rezonansu Schumanna (7.83 / 14.3 / 20.8 / 27.3 Hz)."));
                }
                _ => {
                    v.push(p_bool("log_csv", "Zapisuj zdarzenia do dziennika", true, "Rejestruje wykryte zdarzenia z sygnaturą czasu UTC."));
                }
            }
            v
        }
        AdvEngineKind::HfModes => {
            let mut v = vec![
                p_num("center_tone_hz", "Ton środkowy audio", 400.0, 2600.0, 10.0, "Hz", 1500.0, "Częstotliwość środkowa dekodera w paśmie akustycznym SSB."),
                p_num("shift_hz", "Shift / odstęp tonów", 10.0, 2000.0, 5.0, "Hz", 170.0, "Odstęp częstotliwościowy FSK lub szerokość MFSK."),
                p_num("baud", "Prędkość (Bd)", 1.0, 2400.0, 0.5, "Bd", 45.45, "Prędkość symbolowa transmisji KF."),
                p_bool("reverse", "Odwrócenie polaryzacji (REV)", false, "Zamienia tony MARK/SPACE lub kolejność tonów MFSK."),
                p_bool("afc", "Automatyczne śledzenie (AFC)", true, "Automatycznie dostraja niewielki dryft częstotliwości KF."),
            ];
            if profile == "olivia" || profile == "contestia" || profile == "mfsk" {
                v.push(p_sel("tones", "Liczba tonów MFSK", vec![("4", "4 tony"), ("8", "8 tonów"), ("16", "16 tonów"), ("32", "32 tony")], "8", "Konfiguracja liczby tonów modulacji MFSK/Olivia/Contestia."));
            } else if profile == "weak_sig" || profile == "qrss" {
                v.push(p_sel("cycle_sec", "Cykl czasowy UTC", vec![("7.5", "7.5 s (FT4)"), ("15", "15 s (FT8 / MSK144)"), ("30", "30 s (Q65-30)"), ("60", "60 s (JT65 / JT9 / Q65-60)"), ("120", "120 s (WSPR / FST4-120)")], "15", "Okres ramki zsynchronizowany z zegarem pool.ntp.org."));
            } else if profile == "hf_data" {
                v.push(p_sel("interleaver", "Przeplot (Interleaver)", vec![("auto", "Auto"), ("short", "Krótki (Short)"), ("long", "Długi (Long)")], "auto", "Tryb przeplotu dla STANAG 4285 / MIL-STD-188-110 / PACTOR."));
            }
            v
        }
        AdvEngineKind::CommsPaging => {
            let mut v = vec![
                p_sel("baud", "Prędkość transmisji", vec![("auto", "Auto"), ("300", "300 Bd"), ("512", "512 Bd"), ("1200", "1200 Bd"), ("1600", "1600 Bd"), ("2400", "2400 Bd"), ("3600", "3600 Bd"), ("4800", "4800 Bd"), ("9600", "9600 Bd")], "auto", "Prędkość symbolowa kanału sterującego / pagera / modemu."),
                p_bool("invert", "Inwersja polaryzacji FSK", false, "Odwraca polaryzację dyskryminatora FM."),
                p_num("squelch_db", "Próg detekcji ramki", -115.0, -20.0, 1.0, "dB", -95.0, "Minimalny poziom sygnału aktywujący dekoder."),
            ];
            if profile == "trunking" {
                v.push(p_bool("auto_follow", "Automatyczne śledzenie głosu", true, "Automatycznie przestraja odbiornik na przydzielony kanał rozmówny (Voice Grant)."));
                v.push(p_num("tg_filter", "Filtr Talkgroup (0 = wszystkie)", 0.0, 65535.0, 1.0, "TG", 0.0, "Ogranicza śledzenie do wybranej grupy rozmównej."));
            } else if profile == "cellular" {
                v.push(p_sel("bw_mhz", "Szerokość kanału", vec![("0.2", "200 kHz (GSM/GSM-R/NB-IoT)"), ("1.4", "1.4 MHz (LTE)"), ("5", "5 MHz (UMTS/LTE)"), ("10", "10 MHz (LTE/5G NR)")], "1.4", "Analizowane pasmo nośnej komórkowej."));
            } else if profile == "am_stereo" {
                v.push(p_num("sep_gain", "Separacja stereo L-R", 0.0, 1.5, 0.05, "x", 1.0, "Wzmocnienie podkanału kwadraturowego C-QUAM (pilot 25 Hz)."));
            }
            v
        }
        AdvEngineKind::WidebandIot => {
            let mut v = vec![
                p_num("snr_min_db", "Minimalny SNR detekcji", 3.0, 30.0, 0.5, "dB", 7.0, "Minimalny odstęp od szumu dla rejestracji pakietu / impulsu."),
            ];
            match profile {
                "lora" | "fanet" => {
                    v.push(p_sel("sf", "Spreading Factor (SF)", vec![("auto", "Auto (SF7–SF12)"), ("7", "SF7"), ("8", "SF8"), ("9", "SF9"), ("10", "SF10"), ("11", "SF11"), ("12", "SF12")], "auto", "Współczynnik rozpraszania chirpów CSS LoRa."));
                    v.push(p_sel("bw_khz", "Pasmo LoRa BW", vec![("125", "125 kHz (EU868/Meshtastic)"), ("250", "250 kHz (Meshtastic LongFast)"), ("500", "500 kHz"), ("62.5", "62.5 kHz")], "125", "Szerokość pasma kanału LoRa."));
                    v.push(p_txt("sync_word", "Sync Word (HEX)", "0x12 / 0x34 / 0x2B", "0x34", "Słowo synchronizacji sieci (0x34 LoRaWAN, 0x2B Meshtastic, 0xF1 FANET)."));
                }
                "ook_smart" | "rfid" => {
                    v.push(p_num("min_pulse_us", "Min. impuls OOK", 50.0, 2000.0, 25.0, "µs", 150.0, "Dolny filtr długości impulsu OOK/ASK."));
                    v.push(p_num("gap_end_ms", "Przerwa końca ramki", 2.0, 50.0, 1.0, "ms", 12.0, "Czas ciszy kończący pakiet OOK."));
                    v.push(p_bool("show_raw", "Pokaż surowe ramki HEX", true, "Loguje także nierozpoznane powtarzające się pakiety czujników."));
                }
                "analog_tv" | "fpv" => {
                    v.push(p_sel("tv_std", "Standard wideo", vec![("pal", "PAL / SECAM (625 linii, 50 Hz)"), ("ntsc", "NTSC (525 linii, 60 Hz)")], "pal", "Standard synchronizacji poziomej i pionowej obrazu."));
                    v.push(p_bool("invert_video", "Odwróć polaryzację wideo", false, "Przełącza między modulacją negatywową (PAL/NTSC) a pozytywową."));
                    v.push(p_num("contrast", "Kontrast obrazu", 0.5, 3.0, 0.1, "x", 1.2, "Wzmocnienie luminancji na podglądzie na żywo."));
                }
                "noaa_apt" | "sat_low" | "sat_high" | "cubesat" | "sat_mob" => {
                    v.push(p_bool("doppler_track", "Śledzenie Dopplera", true, "Rejestruje krzywą Dopplera i kompensuje dryft częstotliwości satelity LEO."));
                    v.push(p_sel("framing", "Ramkowanie / Protokół", vec![("auto", "Auto"), ("apt", "NOAA APT 2400 Hz"), ("lrpt", "Meteor LRPT QPSK 72k"), ("ax25", "AX.25 / G3RUH"), ("ccsds", "CCSDS / xRIT / HRPT")], "auto", "Wybór profilu demodulacji satelitarnej."));
                    v.push(p_num("sym_rate", "Prędkość symbolowa", 1200.0, 2000000.0, 100.0, "sps", 72000.0, "Docelowa prędkość symbolowa łącza satelitarnego."));
                }
                "drones" | "rc" | "wireless" | "v2x" => {
                    v.push(p_sel("channel_bw", "Szerokość kanału", vec![("250", "250 kHz"), ("500", "500 kHz"), ("1000", "1 MHz (BLE/nRF24)"), ("2000", "2 MHz (BLE 2M/RC)")], "1000", "Szerokość analizowanego kanału radiowego."));
                    v.push(p_bool("track_hops", "Śledź skoki FHSS", true, "Wykrywa i raportuje sekwencje skoków częstotliwości dronów / RC / Bluetooth."));
                }
                _ => {
                    v.push(p_bool("strict_crc", "Wymagaj poprawnego CRC", true, "Odrzuca ramki z błędem sumy kontrolnej."));
                }
            }
            v
        }
        AdvEngineKind::CustomBuilder => vec![
            p_sel("demod_type", "Typ demodulatora", vec![("ook", "OOK / ASK"), ("fsk", "2-FSK / GFSK"), ("4fsk", "4-FSK"), ("psk", "BPSK / QPSK"), ("afsk", "AFSK (audio)"), ("mfsk", "MFSK"), ("lora", "LoRa CSS"), ("pulse", "Analizator impulsów")], "fsk", "Podstawowa technika modulacji budowanego trybu."),
            p_num("baud_rate", "Prędkość symbolowa", 10.0, 250000.0, 10.0, "Bd", 1200.0, "Prędkość bitowa / symbolowa własnego dekodera."),
            p_num("shift_hz", "Dewiacja / Shift", 50.0, 250000.0, 50.0, "Hz", 2400.0, "Odchylenie częstotliwości dla FSK/AFSK."),
            p_txt("sync_hex", "Słowo synchronizacji (HEX)", "np. 2DD4 lub AAAA", "2DD4", "Sekwencja bajtów otwierająca ramkę."),
            p_num("frame_bytes", "Długość ramki", 2.0, 256.0, 1.0, "B", 16.0, "Liczba bajtów do odczytania po synchronizacji."),
            p_sel("crc_type", "Suma kontrolna", vec![("none", "Brak"), ("crc8", "CRC-8"), ("crc16_ccitt", "CRC-16 CCITT"), ("sum8", "Suma modulo 256")], "crc16_ccitt", "Weryfikacja integralności odebranej ramki."),
        ],
    }
}

macro_rules! feat {
    ($id:expr, $name:expr, $cat_id:expr, $cat_name:expr, $desc:expr, $eng:expr, $prof:expr, $freq:expr, $mode:expr, $lo:expr, $hi:expr, $sr:expr, $codec:expr, $vis:expr, $vk:expr) => {{
        let (adj_lo, adj_hi, adj_sr, native_bw, hw_note) =
            adjust_channel_profile($id, $prof, $freq, $lo, $hi, $sr);
        AdvFeatureSpec {
            id: $id,
            name: $name,
            category_id: $cat_id,
            category_name: $cat_name,
            description: $desc,
            engine: $eng,
            profile: $prof,
            default_freq_hz: $freq,
            default_mode: $mode,
            low_cut_hz: adj_lo,
            high_cut_hz: adj_hi,
            sample_rate_hint: adj_sr,
            native_bw_hz: native_bw,
            hw_limit_note: hw_note,
            codec_id: $codec,
            has_visual: $vis,
            visual_kind: $vk,
            params: default_params_for($eng, $prof),
        }
    }};
}

pub fn build_catalog() -> Vec<AdvFeatureSpec> {
    use AdvEngineKind::*;
    use DemodMode::*;

    vec![
        // =====================================================================
        // 1. STEROWANIE I DRONY (11)
        // =====================================================================
        feat!("rc_ppm_72", "RC model PPM (72 MHz)", "rc_drones", "Sterowanie i Drony", "Analizator i dekoder impulsów PPM klasycznych aparatur RC 35/72 MHz (pozycje kanałów 1–8).", WidebandIot, "rc", 72_010_000, Fm, -10_000.0, 10_000.0, 2_048_000, None, true, "pulses"),
        feat!("rc_moto_dtr", "Motorola DTR (900 MHz FHSS)", "rc_drones", "Sterowanie i Drony", "Analizator przeskoków FHSS i ramek cyfrowych radiotelefonów Motorola DTR 902–928 MHz.", WidebandIot, "rc", 915_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_elrs", "ExpressLRS", "rc_drones", "Sterowanie i Drony", "Detektor pakietów LoRa/FLRC i sekwencji przeskoków ExpressLRS (868/915 MHz oraz 2.4 GHz).", WidebandIot, "lora", 868_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_mavlink", "MAVLink (SiK radio)", "rc_drones", "Sterowanie i Drony", "Dekoder telemetrii dronów MAVLink v1/v2 z modemów SiK 433 / 868 / 915 MHz (GFSK + FHSS).", WidebandIot, "rc", 433_500_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("rc_frsky", "FrSky RC (D8 / D16)", "rc_drones", "Sterowanie i Drony", "Detektor i analizator kanałów FHSS protokołów FrSky ACCST D8/D16 i ACCESS (868 MHz / 2.4 GHz).", WidebandIot, "rc", 868_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_flysky", "FlySky RC (AFHDS / 2A)", "rc_drones", "Sterowanie i Drony", "Analizator przeskoków i aktywności nośnych aparatur FlySky AFHDS / AFHDS 2A.", WidebandIot, "rc", 2_405_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_futaba", "Futaba RC (S-FHSS)", "rc_drones", "Sterowanie i Drony", "Detektor sekwencji skoków i ramek sterujących Futaba S-FHSS / FASST.", WidebandIot, "rc", 2_405_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_spektrum", "Spektrum RC (DSM2 / DSMX)", "rc_drones", "Sterowanie i Drony", "Analizator wiązek DSSS/FHSS systemów RC Spektrum DSM2 i DSMX.", WidebandIot, "rc", 2_410_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_crossfire", "TBS Crossfire", "rc_drones", "Sterowanie i Drony", "Detektor i analizator dalekozasięgowego łącza LoRa/FSK TBS Crossfire 868/915 MHz.", WidebandIot, "lora", 868_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_wfb_openhd", "wfb-ng / OpenHD", "rc_drones", "Sterowanie i Drony", "Analizator cyfrowych łączy wideo FPV wfb-ng / OpenHD (OFDM 2.4 / 5.8 GHz).", WidebandIot, "wireless", 5_800_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rc_nrf24", "nRF24L01 (needs a user test)", "rc_drones", "Sterowanie i Drony", "Dekoder pakietów GFSK Nordic nRF24L01+ (250k / 1M / 2M Enhanced ShockBurst).", WidebandIot, "rc", 2_420_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 2. SIECI BEZPRZEWODOWE (8)
        // =====================================================================
        feat!("net_auracast", "Auracast", "wireless", "Sieci Bezprzewodowe", "Detektor rozgłoszeń audio Bluetooth LE Audio Auracast (kanały reklamowe 37/38/39).", WidebandIot, "wireless", 2_402_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("net_ble", "Bluetooth LE", "wireless", "Sieci Bezprzewodowe", "Analizator pakietów GFSK 1M/2M Bluetooth Low Energy na kanałach 37/38/39 (2402/2426/2480 MHz).", WidebandIot, "wireless", 2_402_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("net_ble_tracker", "BLE tracker detector", "wireless", "Sieci Bezprzewodowe", "Wykrywacz lokalizatorów BLE (AirTag, SmartTag, Tile, Find My) w paśmie 2.4 GHz.", WidebandIot, "wireless", 2_402_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("net_espnow", "ESP-NOW", "wireless", "Sieci Bezprzewodowe", "Detektor ramek bezpołączeniowych Espressif ESP-NOW w paśmie 2.4 GHz.", WidebandIot, "wireless", 2_412_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("net_bt_classic", "Bluetooth Classic", "wireless", "Sieci Bezprzewodowe", "Analizator przeskoków 1600 hop/s i pakietów BR/EDR Bluetooth Classic.", WidebandIot, "wireless", 2_440_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("net_wifi", "Wi-Fi networks", "wireless", "Sieci Bezprzewodowe", "Analizator aktywności kanałów i ramek beacon IEEE 802.11 a/b/g/n/ac/ax (2.4 / 5 GHz).", WidebandIot, "wireless", 2_437_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("net_npr70", "New Packet Radio (NPR-70)", "wireless", "Sieci Bezprzewodowe", "Analizator szerokopasmowej amatorskiej transmisji danych NPR-70 (430–440 MHz 2-GFSK/4-GFSK).", WidebandIot, "wireless", 434_600_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("net_winmor", "WINMOR", "wireless", "Sieci Bezprzewodowe", "Analizator i detektor ramek OFDM poczty radiowej KF WINMOR (500 / 1600 Hz).", HfModes, "hf_data", 14_105_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 3. POJAZDY I DROGI (3)
        // =====================================================================
        feat!("v2x_dsrc_toll", "DSRC road toll (EN 12253)", "vehicles", "Pojazdy i Drogi", "Detektor impulsów i ramek bramownic poboru opłat DSRC 5.8 GHz (CEN EN 12253).", WidebandIot, "v2x", 5_797_500_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("v2x_80211p", "802.11p V2X (ITS-G5, DSRC)", "vehicles", "Pojazdy i Drogi", "Analizator ramek komunikacji pojazd-pojazd ITS-G5 / IEEE 802.11p (5.89–5.92 GHz).", WidebandIot, "v2x", 5_900_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("v2x_cv2x", "C-V2X (structure)", "vehicles", "Pojazdy i Drogi", "Analizator struktury ramek i podnośnych PC5 Sidelink C-V2X (LTE-V2X / NR-V2X 5.9 GHz).", WidebandIot, "v2x", 5_915_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 4. NAWIGACJA LOTNICZA I RADARY (9)
        // =====================================================================
        feat!("nav_airband", "Airband", "air_nav", "Nawigacja Lotnicza i Radary", "Odbiornik lotniczy AM 118–137 MHz z analizą głębokości modulacji, nośnej i blokadą szumów.", NavRadar, "airband", 121_500_000, Am, -4_500.0, 4_500.0, 2_048_000, None, false, "metrics"),
        feat!("nav_vor", "VOR", "air_nav", "Nawigacja Lotnicza i Radary", "Dekoder radiolatarni VOR (108–118 MHz): wyznaczanie radiala 0–360° (faza 30 Hz AM vs 9960 Hz FM) + kod Morse'a ID.", NavRadar, "vor", 113_000_000, Am, -12_000.0, 12_000.0, 2_048_000, None, true, "gauge"),
        feat!("nav_ils", "ILS", "air_nav", "Nawigacja Lotnicza i Radary", "Analizator systemu lądowania ILS (Localizer / Glide Slope): pomiar DDM 90 Hz vs 150 Hz i odchylenia igły.", NavRadar, "ils", 109_500_000, Am, -5_000.0, 5_000.0, 2_048_000, None, true, "gauge"),
        feat!("nav_ndb", "NDB", "air_nav", "Nawigacja Lotnicza i Radary", "Dekoder radiolatarni bezkierunkowych NDB LF/MF (255–526 kHz) z automatycznym odczytem znaku CW (400/1020 Hz).", NavRadar, "ndb", 380_000, Cw, 300.0, 1_200.0, 1_024_000, None, false, "frames"),
        feat!("nav_selcal", "SELCAL (aircraft tone call)", "air_nav", "Nawigacja Lotnicza i Radary", "Dekoder 4-tonowych wywołań selektywnych samolotów ICAO SELCAL (wszystkie 16 tonów A–S).", NavRadar, "selcal", 5_598_000, Usb, 250.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("nav_gbas", "GBAS VDB", "air_nav", "Nawigacja Lotnicza i Radary", "Analizator stacji naziemnych GBAS VDB (108–117.975 MHz, D8PSK 31.5 kbps, ramki TDMA).", NavRadar, "gbas", 112_000_000, Data, -14_000.0, 14_000.0, 2_048_000, None, true, "constellation"),
        feat!("nav_dme", "DME", "air_nav", "Nawigacja Lotnicza i Radary", "Detektor par impulsów odległościomierza lotniczego DME (962–1213 MHz, odstęp 12/36 µs).", NavRadar, "dme", 1_025_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("nav_eloran", "eLoran / Loran-C", "air_nav", "Nawigacja Lotnicza i Radary", "Detektor grup impulsów i interwałów GRI systemu radionawigacji LF 100 kHz eLoran / Loran-C.", NavRadar, "eloran", 100_000, Am, -15_000.0, 15_000.0, 1_024_000, None, true, "pulses"),
        feat!("nav_ils_marker", "ILS marker beacons (75 MHz)", "air_nav", "Nawigacja Lotnicza i Radary", "Detektor radiolatarni znacznikowych ILS 75 MHz: Outer (400 Hz), Middle (1300 Hz) i Inner (3000 Hz).", NavRadar, "ils_marker", 75_000_000, Am, -4_500.0, 4_500.0, 2_048_000, None, false, "metrics"),

        // =====================================================================
        // 5. RADARY (7)
        // =====================================================================
        feat!("rad_modes_up", "Mode S uplink", "radars", "Radary", "Analizator zapytań radarów wtórnych Mode S Uplink na 1030 MHz (impulsy P1/P2/P6 DPSK).", NavRadar, "mode_s_up", 1_030_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("rad_marine", "Marine radar (detect)", "radars", "Radary", "Detektor impulsów, PRF i okresu obrotu anteny radarów morskich (S/X-band).", NavRadar, "radar", 3_050_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("rad_weather", "Weather radar (detect)", "radars", "Radary", "Wykrywacz radarów meteorologicznych (C/S-band): pomiar PRF, szerokości impulsu i skanowania.", NavRadar, "radar", 5_620_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("rad_graves", "GRAVES meteor echoes", "radars", "Radary", "Detektor ech meteorowych i satelitarnych od francuskiego radaru kosmicznego GRAVES (143.050 MHz).", ScienceWeather, "meteor", 143_050_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "waveform"),
        feat!("rad_pulse", "Radar pulse analyser", "radars", "Radary", "Uniwersalny analizator impulsów radarowych: PW (µs), PRI (ms), PRF (Hz), stagger i wykres obwiedni.", NavRadar, "radar", 1_030_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("rad_codar", "CODAR / HF ocean radar", "radars", "Radary", "Analizator radarów oceanograficznych FMCW KF (CODAR / WERA): pomiar częstotliwości przemiatania i szerokości pasma.", NavRadar, "codar", 13_500_000, Usb, 100.0, 10_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rad_ssr", "SSR interrogations (1030 MHz)", "radars", "Radary", "Klasyfikator zapytań radarów kontroli ruchu lotniczego SSR 1030 MHz (Mode A 8 µs, Mode C 21 µs, Mode S).", NavRadar, "ssr", 1_030_000_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),

        // =====================================================================
        // 6. DRONY I LEKKIE LOTNICTWO (6)
        // =====================================================================
        feat!("uav_remote_id", "Drone Remote ID", "drones_ga", "Drony i Lekkie Lotnictwo", "Detektor i parser ramek identyfikacyjnych Drone Remote ID (ASTM F3411 / ASD-STAN BLE & Wi-Fi NAN).", WidebandIot, "drones", 2_402_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("uav_fanet", "FANET", "drones_ga", "Drony i Lekkie Lotnictwo", "Dekoder sieci paralotniowej i dronowej FANET (868.200 MHz LoRa SF7 BW250 Sync 0xF1).", WidebandIot, "fanet", 868_200_000, Am, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("uav_ogn", "OGN tracker", "drones_ga", "Drony i Lekkie Lotnictwo", "Dekoder pozycji szybowców i lekkich statków powietrznych Open Glider Network (868.2 / 868.4 MHz 100 kbps FSK).", WidebandIot, "drones", 868_200_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("uav_flarm", "FLARM", "drones_ga", "Drony i Lekkie Lotnictwo", "Odbiornik systemu antykolizyjnego szybowców i śmigłowców FLARM (868.2 / 868.4 MHz).", WidebandIot, "drones", 868_200_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("uav_pilotaware", "PilotAware P3i", "drones_ga", "Drony i Lekkie Lotnictwo", "Dekoder pakietów telemetrii lotniczej PilotAware P3i (869.525 MHz FSK).", WidebandIot, "drones", 869_525_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("uav_dji", "DJI drones", "drones_ga", "Drony i Lekkie Lotnictwo", "Wykrywacz sygnałów i ramek OcuSync / DroneID dronów DJI (2.4 / 5.8 GHz).", WidebandIot, "drones", 2_440_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 7. ŁĄCZNOŚĆ RADIOWA (24)
        // =====================================================================
        feat!("com_dmr", "DMR", "radio_comms", "Łączność Radiowa", "Wbudowany dekoder mowy i metadanych DMR Tier II/III (BS/MS/DMO, TS1/TS2, Color Code, TG, AMBE+2).", CommsPaging, "dmr", 438_800_000, Dmr, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_dv_auto", "Digital voice (auto)", "radio_comms", "Łączność Radiowa", "Automatyczny klasyfikator mowy cyfrowej (rozpoznaje synchronizację DMR, P25, NXDN, YSF, D-STAR, M17, dPMR).", CommsPaging, "dv_auto", 438_800_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_nxdn", "NXDN", "radio_comms", "Łączność Radiowa", "Dekoder NXDN48/96 (IDAS/NEXEDGE) z obsługą SACCH, RAN oraz 15-bitowego Scramblera.", CommsPaging, "nxdn", 150_500_000, Nxdn, -4_000.0, 4_000.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_p25", "P25", "radio_comms", "Łączność Radiowa", "Dekoder APCO P25 Phase 1 (C4FM IMBE + trunking TSDU/TSBK i śledzenie Voice Grant).", CommsPaging, "p25", 155_000_000, P25, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_p25_p2", "P25 Phase 2", "radio_comms", "Łączność Radiowa", "Analizator i dekoder 2-szczelinowego TDMA APCO P25 Phase 2 (H-DQPSK 6000 sps).", CommsPaging, "trunking", 770_000_000, P25, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), true, "constellation"),
        feat!("com_dpmr", "dPMR / PMR446", "radio_comms", "Łączność Radiowa", "Dekoder cyfrowego standardu dPMR446 (4FSK 2400 sps, kanały 6.25 kHz 446.1–446.2 MHz).", CommsPaging, "dv_auto", 446_103_125, Fm, -3_200.0, 3_200.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_cb", "CB radio", "radio_comms", "Łączność Radiowa", "Odbiornik CB Radio 27 MHz (40 kanałów PL/EU, AM/FM/SSB + pomiar dewiacji i nośnej).", CommsPaging, "analog_voice", 27_180_000, Am, -4_500.0, 4_500.0, 2_048_000, None, false, "metrics"),
        feat!("com_frs_gmrs", "FRS / GMRS", "radio_comms", "Łączność Radiowa", "Odbiornik kanałów FRS / GMRS (462–467 MHz NFM) z detekcją tonów CTCSS/DCS.", CommsPaging, "analog_voice", 462_562_500, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("com_pmr446", "PMR446 analog", "radio_comms", "Łączność Radiowa", "Odbiornik 16 kanałów analogowych PMR446 (446.00625–446.19375 MHz) z CTCSS/DCS.", CommsPaging, "analog_voice", 446_006_250, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("com_fm_twoway", "FM (two-way radio)", "radio_comms", "Łączność Radiowa", "Profesjonalny odbiornik NFM radiotelefonów służbowych i amatorskich z miernikiem dewiacji i CTCSS/DCS.", CommsPaging, "analog_voice", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("com_mdc1200", "MDC-1200", "radio_comms", "Łączność Radiowa", "Dekoder sygnalizacji Motorola MDC-1200 (1200 bps MSK: PTT ID, Emergency, Call Alert, Status).", NavRadar, "mdc1200", 155_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("com_wmic", "Wireless mic finder", "radio_comms", "Łączność Radiowa", "Wyszukiwacz mikrofonów bezprzewodowych UHF/VHF (wykrywa nośne FM z tonem pilota 32.768 kHz).", Rfi, "birdie", 520_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("com_fleetsync", "Kenwood FleetSync", "radio_comms", "Łączność Radiowa", "Dekoder pakietów PTT ID, statusów i GPS systemu Kenwood FleetSync (1200/2400 bps MSK).", NavRadar, "fleetsync", 155_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("com_tones", "Tone decoders (CTCSS, DCS, DTMF, 5-Tone)", "radio_comms", "Łączność Radiowa", "Zunifikowany dekoder tonów: CTCSS (67–254 Hz), DCS, DTMF (0–9, A–D, *, #), ZVEI, CCIR i EEA.", NavRadar, "tones", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("com_tetra", "TETRA", "radio_comms", "Łączność Radiowa", "Dekoder i analizator sieci trankingowych TETRA (π/4-DQPSK 18 ksps, MCC/MNC, ramki TDMA).", CommsPaging, "tetra", 392_000_000, Tetra, -14_000.0, 14_000.0, 2_048_000, None, true, "constellation"),
        feat!("com_tetrapol", "TETRAPOL", "radio_comms", "Łączność Radiowa", "Analizator kanałów i ramek GMSK 8 kbps sieci cyfrowej TETRAPOL (380–400 MHz).", CommsPaging, "trunking", 390_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("com_mpt1327", "MPT1327 trunking", "radio_comms", "Łączność Radiowa", "Dekoder kanału sterującego MPT1327 (1200 bps FFSK: SYSID, GTC przydziały kanałów, AHY).", CommsPaging, "trunking", 160_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("com_ltr", "LTR trunking", "radio_comms", "Łączność Radiowa", "Dekoder podakustycznych danych sterujących Logic Trunked Radio (LTR 300 bps: Area/Home/Free/ID).", CommsPaging, "trunking", 460_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("com_moto_t2", "Motorola Type II", "radio_comms", "Łączność Radiowa", "Dekoder kanału sterującego Motorola Type II SmartNet/SmartZone (3600 bps FSK, OSW).", CommsPaging, "trunking", 855_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("com_tetra_dmo", "TETRA DMO", "radio_comms", "Łączność Radiowa", "Detektor i analizator łączności bezpośredniej TETRA Direct Mode Operation (DMO π/4-DQPSK).", CommsPaging, "tetra", 390_012_500, Tetra, -14_000.0, 14_000.0, 2_048_000, None, true, "constellation"),
        feat!("com_opensky", "OpenSky identifier", "radio_comms", "Łączność Radiowa", "Identyfikator stacji bazowych i nośnych TDMA Harris OpenSky (4FSK 9600/19200 bps).", CommsPaging, "trunking", 855_000_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),
        feat!("com_edacs", "EDACS trunking", "radio_comms", "Łączność Radiowa", "Dekoder kanału sterującego EDACS Wide/Narrow (9600 / 4800 bps FSK, LCN, AFS Talkgroups).", CommsPaging, "trunking", 855_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("com_voice_inv", "Voice inversion scrambler", "radio_comms", "Łączność Radiowa", "Dekoder mowy z inwersją częstotliwości na żywo (regulowana częstotliwość inwersji 2000–4200 Hz, np. 3023 Hz).", NavRadar, "voice_inv", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("com_dcr", "DCR (Japan digital convenience radio)", "radio_comms", "Łączność Radiowa", "Analizator japońskiego standardu ARIB STD-T98 DCR (351 MHz 4FSK 2400 sps).", CommsPaging, "dv_auto", 351_200_000, Fm, -4_000.0, 4_000.0, 2_048_000, Some("dsd_fme"), false, "frames"),

        // =====================================================================
        // 8. POGODA I SONDY (6)
        // =====================================================================
        feat!("wx_noaa_same", "NOAA Weather Radio SAME", "weather_probes", "Pogoda i Sondy", "Dekoder alarmów pogodowych NOAA Weather Radio SAME / EAS (520.83 Bd AFSK, komunikaty ZCZC).", ScienceWeather, "noaa_same", 162_550_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("wx_radiosonde", "Radiosonde", "weather_probes", "Pogoda i Sondy", "Dekoder sond meteorologicznych 400–406 MHz (Vaisala RS41, Graw DFM09/17, Meteomodem M10/M20 — GPS, temp, wysokość).", ScienceWeather, "radiosonde", 403_000_000, Fm, -8_000.0, 8_000.0, 2_048_000, None, false, "frames"),
        feat!("wx_horus", "Horus balloons", "weather_probes", "Pogoda i Sondy", "Dekoder balonów stratosferycznych HAB Horus Binary 4FSK (100 Bd, 434 MHz — pozycja GPS i telemetria).", ScienceWeather, "horus", 434_200_000, Usb, 200.0, 3_000.0, 2_048_000, None, false, "frames"),
        feat!("wx_time_sig", "Time signals", "weather_probes", "Pogoda i Sondy", "Dekoder wzorców czasu VLF/LF/HF: DCF77 (77.5 kHz BCD), MSF (60 kHz), WWVB, RWM i WWV.", ScienceWeather, "time_signal", 77_500, Am, -1_500.0, 1_500.0, 1_024_000, None, true, "waveform"),
        feat!("wx_eczas", "e-Czas (225 kHz, Poland)", "weather_probes", "Pogoda i Sondy", "Dekoder polskiego sygnału czasu e-Czas GUM nadawanego w fazie nośnej PR1 Solec Kujawski (225 kHz).", ScienceWeather, "eczas", 225_000, Sam, -2_500.0, 2_500.0, 1_024_000, None, true, "waveform"),
        feat!("wx_ssdv", "SSDV pictures", "weather_probes", "Pogoda i Sondy", "Odbiornik i reasembler obrazów SSDV (Slow Scan Digital Video) z balonów HAB i satelitów CubeSat.", ScienceWeather, "ssdv", 434_450_000, Usb, 200.0, 3_200.0, 2_048_000, None, true, "image"),

        // =====================================================================
        // 9. NAUKA I POMIARY (15)
        // =====================================================================
        feat!("sci_jove_burst", "Radio Jove bursts", "science", "Nauka i Pomiary", "Detektor burz radiowych Jowisza (L-bursts / S-bursts) na 20.1 MHz z wykresem natężenia.", ScienceWeather, "radio_jove", 20_100_000, Am, -6_000.0, 6_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_beacon_prop", "Beacon propagation monitor", "science", "Nauka i Pomiary", "Monitor propagacji radiolatarni IBP/NCDXF (14.100–28.200 MHz) z rejestracją SNR w czasie.", ScienceWeather, "propagation", 14_100_000, Cw, 400.0, 1_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_fading", "Fading analyser", "science", "Nauka i Pomiary", "Analizator zaników propagacyjnych QSB: głębokość zaniku (dB), częstotliwość fadingu (Hz) i rozrzut Dopplera.", ScienceWeather, "fading", 7_100_000, Sam, -4_500.0, 4_500.0, 2_048_000, None, true, "waveform"),
        feat!("sci_sferics", "Sferics (lightning)", "science", "Nauka i Pomiary", "Detektor wyładowań atmosferycznych VLF/LF (sferics): licznik błyskawic/min i energia impulsów.", ScienceWeather, "sferics", 9_000, Am, -4_500.0, 4_500.0, 1_024_000, None, true, "pulses"),
        feat!("sci_lightning_net", "Lightning position (network)", "science", "Nauka i Pomiary", "Rejestrator znaczników czasu TOA (synchronizacja NTP) impulsów wyładowań atmosferycznych dla sieci lokalizacji.", ScienceWeather, "sferics", 9_000, Am, -4_500.0, 4_500.0, 1_024_000, None, true, "pulses"),
        feat!("sci_schumann", "Schumann resonance monitor", "science", "Nauka i Pomiary", "Monitor modów rezonansu Schumanna w paśmie ELF (7.83 / 14.3 / 20.8 / 27.3 / 33.8 Hz).", ScienceWeather, "schumann", 50, Data, -50.0, 50.0, 250_000, None, true, "spectrum"),
        feat!("sci_whistler", "Whistler and tweek detector", "science", "Nauka i Pomiary", "Wykrywacz świstów magnetosferycznych (whistlers) i impulsów tweek w paśmie VLF (1–12 kHz).", ScienceWeather, "whistler", 5_000, Usb, 300.0, 10_000.0, 1_024_000, None, true, "waveform"),
        feat!("sci_radio_jove", "Radio Jove", "science", "Nauka i Pomiary", "Odbiornik radioastronomiczny NASA Radio Jove (20.1 MHz): kalibrowana krzywa temperatury jasnościowej i rozbłysków.", ScienceWeather, "radio_jove", 20_100_000, Am, -5_000.0, 5_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_ecallisto", "e-CALLISTO solar bursts", "science", "Nauka i Pomiary", "Monitor słonecznych rozbłysków radiowych typu II/III/IV (45–870 MHz) z rejestracją widmową.", ScienceWeather, "solar", 55_000_000, Am, -15_000.0, 15_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_supersid", "SuperSID (VLF)", "science", "Nauka i Pomiary", "Monitor nagłych zaburzeń jonosferycznych SuperSID (śledzenie mocy stacji VLF 15–60 kHz: DHO38, NAA, GQD).", ScienceWeather, "supersid", 23_400, Cw, 200.0, 1_000.0, 1_024_000, None, true, "waveform"),
        feat!("sci_riometer", "Riometer", "science", "Nauka i Pomiary", "Riometr 30 / 38.2 MHz — pomiar absorpcji kosmicznego szumu radiowego w jonosferze (dB względem krzywej QDC).", ScienceWeather, "riometer", 38_200_000, Am, -15_000.0, 15_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_pulsar", "Pulsar folding", "science", "Nauka i Pomiary", "Składanie epok (Epoch Folding) dla obserwacji pulsarów radioastronomicznych z konfigurowalnym okresem P0 (ms).", ScienceWeather, "pulsar", 408_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "waveform"),
        feat!("sci_meteor", "Meteor scatter", "science", "Nauka i Pomiary", "Licznik i rejestrator odbić od śladów meteorowych (czas trwania pingu, szczyt SNR, przesunięcie Dopplera).", ScienceWeather, "meteor", 143_050_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "waveform"),
        feat!("sci_ionosonde", "Ionospheric sounders", "science", "Nauka i Pomiary", "Detektor przemiatających sond jonosferycznych FMCW (chirpsounder) i obliczenie szybkości przemiatania kHz/s.", ScienceWeather, "ionosonde", 10_000_000, Usb, 200.0, 4_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sci_radio_astro", "Radio astronomy", "science", "Nauka i Pomiary", "Integracyjny spektrometr linii wodoru HI (1420.405 MHz) i kontinuum z długoczasowym uśrednianiem widma.", ScienceWeather, "radio_astro", 1_420_405_000, Usb, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 10. RADIOFONIA (11)
        // =====================================================================
        feat!("bc_dab", "DAB / DAB+", "broadcast", "Radiofonia", "Wbudowany odbiornik radia cyfrowego DAB/DAB+ (Pasmo III / L-Band, HE-AAC, FIC, MOT slideshow).", CommsPaging, "broadcast", 223_936_000, Dab, -22_000.0, 22_000.0, 2_048_000, Some("welle_cli"), false, "metrics"),
        feat!("bc_fm_adv", "FM", "broadcast", "Radiofonia", "Zaawansowany odbiornik UKF FM 240 kSPS ze Stereo, pełnym dekoderem RDS IEC 62106 i analizą MPX.", CommsPaging, "broadcast", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, false, "metrics"),
        feat!("bc_drm", "DRM", "broadcast", "Radiofonia", "Analizator i dekoder radia cyfrowego KF/UKF Digital Radio Mondiale (OFDM FAC/SDC/MSC).", CommsPaging, "broadcast", 6_070_000, Drm, -5_000.0, 5_000.0, 2_048_000, Some("dream"), true, "constellation"),
        feat!("bc_hdr", "HD Radio", "broadcast", "Radiofonia", "Odbiornik i analizator pasm bocznych IBOC HD Radio (FM/AM) z integracją nrsc5.", CommsPaging, "broadcast", 98_500_000, Hdr, -110_000.0, 110_000.0, 2_048_000, Some("nrsc5"), true, "spectrum"),
        feat!("bc_am", "AM broadcast", "broadcast", "Radiofonia", "Odbiornik radiofonii długich/średnich/krótkich fal (AM / Synchronous AM) z analizą nośnej.", CommsPaging, "broadcast", 225_000, Sam, -4_500.0, 4_500.0, 1_024_000, None, false, "metrics"),
        feat!("bc_am_stereo", "AM stereo (C-QUAM)", "broadcast", "Radiofonia", "Dekoder kwadraturowy AM Stereo Motorola C-QUAM (detekcja pilota 25 Hz i separacja L-R).", CommsPaging, "am_stereo", 1_000_000, Sam, -6_000.0, 6_000.0, 1_024_000, None, true, "constellation"),
        feat!("bc_cdr", "CDR", "broadcast", "Radiofonia", "Analizator chińskiego standardu radiofonii cyfrowej China Digital Radio (CDR OFDM FM).", CommsPaging, "broadcast", 98_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("bc_fm_mod_mon", "FM modulation monitor", "broadcast", "Radiofonia", "Monitor modulacji FM Broadcast: szczytowa dewiacja (±75 kHz), moc MPX (dBr), pilot 19 kHz i podnośna RDS 57 kHz.", Meter, "fm_dev", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "gauge"),
        feat!("bc_stl", "STL link (studio-to-transmitter)", "broadcast", "Radiofonia", "Odbiornik i monitor dosyłów radiowych Studio-to-Transmitter Link (UHF 300–960 MHz).", CommsPaging, "broadcast", 948_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, false, "metrics"),
        feat!("bc_darc", "DARC", "broadcast", "Radiofonia", "Detektor i analizator podnośnej danych FM DARC 76 kHz (16 kbps LMSK — ETSI EN 300 751).", CommsPaging, "darc", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, false, "frames"),
        feat!("bc_am_mod_mon", "AM modulation monitor", "broadcast", "Radiofonia", "Monitor modulacji AM: głębokość modulacji +m% / -m%, asymetria nośnej i detektor przesterowania (>100%).", Meter, "am_mod", 225_000, Am, -5_000.0, 5_000.0, 1_024_000, None, true, "gauge"),

        // =====================================================================
        // 11. DANE LOTNICZE (12)
        // =====================================================================
        feat!("av_adsb", "ADS-B", "aviation_data", "Dane Lotnicze", "Wbudowany dekoder transponderów lotniczych 1090 MHz Mode-S / ADS-B DF17 (ICAO, pozycja, wysokość, prędkość).", WidebandIot, "aviation", 1_090_000_000, Adsb, -22_000.0, 22_000.0, 2_048_000, Some("dump1090"), false, "frames"),
        feat!("av_mode_ac", "Mode A/C", "aviation_data", "Dane Lotnicze", "Dekoder impulsów transponderów lotniczych Mode A (kod Squawk) i Mode C (wysokość Gillham) na 1090 MHz.", WidebandIot, "mode_ac", 1_090_000_000, Adsb, -22_000.0, 22_000.0, 2_048_000, Some("dump1090"), true, "pulses"),
        feat!("av_acars", "ACARS", "aviation_data", "Dane Lotnicze", "Wbudowany dekoder depesz lotniczych ACARS VHF (2400 bps AM-MSK: 131.550 / 131.725 / 131.525 MHz).", WidebandIot, "acars", 131_550_000, Acars, -5_000.0, 5_000.0, 2_048_000, Some("acarsdec"), false, "frames"),
        feat!("av_vdl2", "VDL2", "aviation_data", "Dane Lotnicze", "Analizator i dekoder łącza danych lotniczych VDL Mode 2 (136.975 MHz, 31.5 kbps D8PSK, AVLC/ACARS).", WidebandIot, "vdl2", 136_975_000, Data, -14_000.0, 14_000.0, 2_048_000, Some("dumpvdl2"), true, "constellation"),
        feat!("av_vdl4", "VDL4", "aviation_data", "Dane Lotnicze", "Analizator łącza STDMA lotniczego VDL Mode 4 (19.2 kbps GFSK w paśmie 118–137 MHz).", WidebandIot, "aviation", 136_925_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),
        feat!("av_vdl3", "VDL3", "aviation_data", "Dane Lotnicze", "Analizator struktury ramek TDMA/D8PSK cyfrowej łączności lotniczej VDL Mode 3.", WidebandIot, "vdl2", 136_900_000, Data, -14_000.0, 14_000.0, 2_048_000, None, true, "constellation"),
        feat!("av_hfdl", "HFDL", "aviation_data", "Dane Lotnicze", "Analizator lotniczego łącza danych KF HFDL (ARINC 635, 1800 sps BPSK/QPSK/8PSK w pasmach 3–22 MHz).", HfModes, "hf_data", 8_942_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "constellation"),
        feat!("av_uat", "UAT", "aviation_data", "Dane Lotnicze", "Odbiornik i analizator 978 MHz UAT (Universal Access Transceiver: ADS-B USA / FIS-B / TIS-B).", WidebandIot, "aviation", 978_000_000, Adsb, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("av_ldacs", "LDACS (structure)", "aviation_data", "Dane Lotnicze", "Analizator struktury podnośnych OFDM L-Band Digital Aeronautical Communications System (964–1156 MHz).", WidebandIot, "aviation", 985_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("av_aeromacs", "AeroMACS (structure)", "aviation_data", "Dane Lotnicze", "Analizator widma i ramek OFDMA lotniskowej sieci AeroMACS (5091–5150 MHz, IEEE 802.16e).", WidebandIot, "aviation", 5_100_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("av_adsl", "ADS-L", "aviation_data", "Dane Lotnicze", "Dekoder europejskiego standardu lekkiego lotnictwa ADS-L (868.2 / 868.4 MHz — SRD-860).", WidebandIot, "drones", 868_200_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("av_asterix", "ASTERIX", "aviation_data", "Dane Lotnicze", "Parser i monitor rekordów dozorowania Eurocontrol ASTERIX (Cat 021 / 048 / 062) z danych ADS-B/SSR.", WidebandIot, "aviation", 1_090_000_000, Adsb, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 12. KRÓTKOFALARSTWO - TEKST (19)
        // =====================================================================
        feat!("hft_classifier", "Passband signal classifier", "ham_text", "Krótkofalarstwo - Tekst", "Automatyczny klasyfikator emisji w paśmie SSB/KF (rozpoznaje CW, RTTY, PSK31, MFSK, FT8/FT4, OFDM, SSB, AM).", HfModes, "classifier", 14_074_000, Usb, 100.0, 3_200.0, 2_048_000, None, true, "spectrum"),
        feat!("hft_throb", "Throb", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder dwutonowej emisji KF Throb / ThrobX (1 / 2 / 4 Bd, 9 tonów).", HfModes, "mfsk", 14_072_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_psk31", "PSK31", "ham_text", "Krótkofalarstwo - Tekst", "Wbudowany dekoder BPSK31 / QPSK31 (31.25 Bd, Varicode) dla pasm KF.", HfModes, "psk", 14_070_000, Psk31, 200.0, 2_800.0, 2_048_000, Some("fldigi"), true, "constellation"),
        feat!("hft_mt63", "MT63", "ham_text", "Krótkofalarstwo - Tekst", "Analizator i dekoder 64-nośnej emisji OFDM MT63 (500 / 1000 / 2000 Hz, korekcja błędów Walsh).", HfModes, "hf_data", 14_109_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), true, "spectrum"),
        feat!("hft_fsq", "FSQ", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder Fast Simple QSO (FSQ — 33-tonowy offsetowy MFSK 2 / 3 / 4.5 / 6 Bd).", HfModes, "mfsk", 7_104_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_ifkp", "IFKP", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder Incremental Frequency Keying Plus (IFKP 0.5 / 1.0 / 2.0, 33 tony).", HfModes, "mfsk", 14_073_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_sitor", "SITOR", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder dalekopisu morskiego i amatorskiego SITOR-A / SITOR-B / AMTOR (100 Bd FSK 170 Hz, kod CCIR-476).", HfModes, "fsk", 14_085_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_ardop", "ARDOP", "ham_text", "Krótkofalarstwo - Tekst", "Analizator ramek protokołu danych KF ARDOP (Winlink 200 / 500 / 1000 / 2000 Hz, 4FSK/PSK/QAM).", HfModes, "hf_data", 14_102_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "constellation"),
        feat!("hft_js8call", "JS8Call", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder słabosygnałowego czatu KF JS8Call (8-GFSK, cykle 10/15/30 s, 7.078 / 14.078 MHz).", HfModes, "weak_sig", 14_078_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hft_rtty", "RTTY", "ham_text", "Krótkofalarstwo - Tekst", "Wbudowany dekoder dalekopisu RTTY (45.45 / 50 / 75 Bd, shift 170 / 425 / 850 Hz, Baudot ITA2).", HfModes, "fsk", 14_080_000, Rtty, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_cw", "CW", "ham_text", "Krótkofalarstwo - Tekst", "Wbudowany adaptacyjny dekoder telegrafii CW (Morse 5–45 WPM) z pomiarem tempa.", HfModes, "cw", 14_025_000, Cw, 400.0, 1_000.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_olivia", "Olivia", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder wielotonowej emisji KF Olivia (4/8/16/32 tony, pasmo 250/500/1000 Hz, odporność na QRN).", HfModes, "olivia", 14_107_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_contestia", "Contestia", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder szybkiej odmiany Olivii — Contestia (4/250, 8/250, 8/500, 16/500).", HfModes, "contestia", 14_107_500, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_mfsk", "MFSK", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder MFSK16 / MFSK32 (16-tonowy FSK z przeplotem i kodem splotowym FEC).", HfModes, "mfsk", 14_080_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_thor", "THOR", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder emisji IFK THOR (THOR11 / THOR16 / THOR22 — 18 tonów, wysoka odporność na dryft).", HfModes, "mfsk", 14_073_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_dominoex", "DominoEX", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder emisji MFSK DominoEX (4/8/11/16/22 — 18 tonów bez FEC, kodowanie różnicowe).", HfModes, "mfsk", 14_073_000, Usb, 200.0, 2_800.0, 2_048_000, Some("fldigi"), false, "frames"),
        feat!("hft_cp16", "CP16", "ham_text", "Krótkofalarstwo - Tekst", "Analizator i dekoder 16-tonowej emisji KF CP16.", HfModes, "mfsk", 14_073_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hft_hell", "Hellschreiber", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder optycznego dalekopisu Feld-Hell / FSK-Hell z podglądem paska pikselowego na żywo!", HfModes, "hell", 14_063_000, Usb, 400.0, 2_200.0, 2_048_000, Some("fldigi"), true, "image"),
        feat!("hft_ros", "ROS (HF)", "ham_text", "Krótkofalarstwo - Tekst", "Dekoder emisji z rozpraszaniem częstotliwości ROS HF (4/8/16 Bd, 144 tonów MF-FSK).", HfModes, "mfsk", 14_101_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 13. SAT. POGODOWE - WYSOKA SZYBK. (38 — kompletna lista!)
        // =====================================================================
        feat!("sat_hrpt", "HRPT / AHRPT", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Odbiornik i analizator L-Band HRPT / AHRPT (1698–1710 MHz, 665.4 kbps / 3.5 Mbps BPSK/QPSK).", WidebandIot, "sat_high", 1_707_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_noaa_hrpt", "NOAA HRPT", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NOAA 15/18/19 HRPT L-Band (1698 / 1707 MHz, 665.4 kbps split-phase BPSK, AVHRR).", WidebandIot, "sat_high", 1_707_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_noaa_gac", "NOAA GAC", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NOAA Global Area Coverage (GAC) L/S-Band zrzut pamięci pokładowej.", WidebandIot, "sat_high", 1_698_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_meteor_hrpt", "Meteor HRPT", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Meteor-M N2-3 / N2-4 HRPT (1700 MHz, 665.4 kbps BPSK, obrazy MSU-MR).", WidebandIot, "sat_high", 1_700_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_aws_lband", "AWS L-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ESA Arctic Weather Satellite (AWS) L-Band downlink telemetry & radiometer.", WidebandIot, "sat_high", 1_702_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_msg_raw", "MSG Raw Data", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Meteosat Second Generation (MSG SEVIRI) surowy strumień danych L-Band (1695.15 MHz).", WidebandIot, "sat_high", 1_695_150_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_himawari", "HimawariCast", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "JMA HimawariCast DVB-S2 / C-Band transmisja obrazów geostacjonarnych Himawari-8/9.", WidebandIot, "sat_high", 4_148_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "spectrum"),
        feat!("sat_geonetcast", "GeoNetCast", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GEONETCast / EUMETCast satelitarny system dystrybucji danych środowiskowych i pogodowych.", WidebandIot, "sat_high", 1_694_100_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "spectrum"),
        feat!("sat_goes_grb", "GOES GRB", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GOES-16/18/19 Rebroadcast (GRB) L-Band (1686.6 MHz, DVB-S2 8PSK).", WidebandIot, "sat_high", 1_686_600_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_goes_gvar", "GOES GVAR", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GOES Variable (GVAR) 2.11 Mbps BPSK (1685.7 MHz).", WidebandIot, "sat_high", 1_685_700_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_goes_cda", "GOES CDA", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GOES Command and Data Acquisition (CDA) telemetria L-Band.", WidebandIot, "sat_high", 1_693_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_goes_mdl", "GOES MDL", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GOES Multi-use Data Link (MDL) L-Band (1681.478 MHz).", WidebandIot, "sat_high", 1_681_478_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_gk2a_uhrit", "GK-2A UHRIT", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GEO-KOMPSAT-2A Ultra High Rate Information Transmission (L-Band 1692.14 MHz).", WidebandIot, "sat_high", 1_692_140_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_gk2a_cdas", "GK-2A CDAS", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "GEO-KOMPSAT-2A CDAS L-Band surowy zrzut danych.", WidebandIot, "sat_high", 1_695_400_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_sband_ccsds", "S-band CCSDS", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Uniwersalny analizator i dekoder ramek CCSDS w paśmie S-Band (2200–2300 MHz).", WidebandIot, "sat_high", 2_245_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_jpss_npp", "JPSS HRD (NPP, NOAA-20)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Suomi NPP / NOAA-20 High Rate Data (X-Band 7812 MHz / downconverter IF, VIIRS).", WidebandIot, "sat_high", 1_712_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_jpss_n21", "JPSS HRD (NOAA-21)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NOAA-21 (JPSS-2) High Rate Data (X-Band / IF, VIIRS/CrIS/ATMS).", WidebandIot, "sat_high", 1_712_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_eos_aqua", "EOS DB (Aqua, Aura)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NASA EOS Aqua / Aura Direct Broadcast (X-Band 8160 MHz / IF, MODIS).", WidebandIot, "sat_high", 1_660_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_eos_terra", "EOS DB (Terra)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NASA EOS Terra Direct Broadcast (X-Band 8212.5 MHz / IF, MODIS).", WidebandIot, "sat_high", 1_712_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_metop_x", "MetOp X-band dump", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "EUMETSAT MetOp-B/C X-Band high-rate dump (7800 MHz / IF).", WidebandIot, "sat_high", 1_701_300_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_metop_sg", "MetOp-SG DDB", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "MetOp Second Generation Direct Data Broadcast (X-Band / IF).", WidebandIot, "sat_high", 1_701_300_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_landsat_x", "Landsat 8/9 X-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Landsat 8/9 OLI/TIRS X-Band downlink (8212.5 MHz / IF).", WidebandIot, "sat_high", 1_712_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_landsat_s", "Landsat 8/9 S-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Landsat 8/9 S-Band telemetria pokładowa (2272.5 MHz).", WidebandIot, "sat_high", 2_272_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_proba_s", "Proba S-band dump", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ESA PROBA-1/2/V S-Band zrzut danych (2235 MHz).", WidebandIot, "sat_high", 2_235_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_probav_x", "Proba-V X-band dump", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ESA PROBA-V X-Band high-rate downlink (8170 MHz / IF).", WidebandIot, "sat_high", 1_670_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_gcom_w1", "GCOM-W1", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "JAXA GCOM-W1 (Shizuku) AMSR2 Direct Broadcast (X-Band / IF).", WidebandIot, "sat_high", 1_665_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_gcom_c1", "GCOM-C1", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "JAXA GCOM-C1 (Shikisai) SGLI Direct Broadcast (X-Band / IF).", WidebandIot, "sat_high", 1_665_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_stereo_hr", "STEREO high rate", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "NASA STEREO-A heliofizyczny downlink X-Band / S-Band.", WidebandIot, "sat_high", 2_270_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_oceansat2", "Oceansat-2 DB", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ISRO Oceansat-2 X-Band OCM Direct Broadcast (IF).", WidebandIot, "sat_high", 1_690_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_oceansat3", "Oceansat-3 L-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ISRO EOS-06 / Oceansat-3 L-Band HRPT (1702.5 MHz).", WidebandIot, "sat_high", 1_702_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_fy3_ahrpt", "FengYun-3 AHRPT (FY-3B/C/D/E/F/G)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "CMA FengYun-3 L-Band AHRPT (1701.3 / 1704.5 MHz, 4.2 Mbps QPSK).", WidebandIot, "sat_high", 1_704_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_metop_ahrpt", "MetOp AHRPT (MetOp-B/C)", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "EUMETSAT MetOp-B/C L-Band AHRPT (1701.3 MHz, 3.5 Mbps QPSK).", WidebandIot, "sat_high", 1_701_300_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_fengyun3_x", "FengYun-3 DPT X-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "FengYun-3 X-Band DPT MERSI high-rate downlink (IF).", WidebandIot, "sat_high", 1_704_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_coriolis", "Coriolis WindSat", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Coriolis WindSat S-Band telemetry & radiometer downlink (2255 MHz).", WidebandIot, "sat_high", 2_255_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_dmsp", "DMSP RTD", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "DMSP F16/F17/F18 S-Band Real-Time Data (2207.5 / 2252.5 MHz).", WidebandIot, "sat_high", 2_207_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_hinode", "Hinode / Solar-B", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "JAXA Hinode S-Band telemetry downlink (2282.5 MHz).", WidebandIot, "sat_high", 2_282_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_jason3", "Jason-3 / Sentinel-6", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "Altymetria oceaniczna Jason-3 / Sentinel-6 S-Band downlink (2247.5 MHz).", WidebandIot, "sat_high", 2_247_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sat_cryosat", "CryoSat-2 / Swarm S-band", "sat_wx_high", "Sat. Pogodowe - Wysoka Szybk.", "ESA CryoSat-2 / Swarm S-Band CCSDS telemetry (2225 MHz).", WidebandIot, "sat_high", 2_225_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),

        // =====================================================================
        // 14. MIERNIKI (17)
        // =====================================================================
        feat!("mtr_mer", "Modulation quality (MER) meter", "meters", "Mierniki", "Miernik jakości modulacji MER (dB) i EVM (%) dla sygnałów PSK/FSK/QAM z podglądem konstelacji.", Meter, "mer", 145_500_000, Data, -12_500.0, 12_500.0, 2_048_000, None, true, "constellation"),
        feat!("mtr_carrier_acc", "Carrier frequency accuracy meter", "meters", "Mierniki", "Precyzyjny miernik odstrojenia częstotliwości nośnej (błąd w Hz i ppm, interpolacja FFT/fazy).", Meter, "carrier_acc", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_ptt_duty", "PTT and duty-cycle logger", "meters", "Mierniki", "Rejestrator naciśnięć PTT, czasu trwania transmisji i współczynnika wypełnienia (Duty Cycle %).", Meter, "ptt_duty", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "waveform"),
        feat!("mtr_sdr_health", "SDR input health meter", "meters", "Mierniki", "Diagnostyka wejścia ADC RTL-SDR: przesterowanie (clipping %), offset DC I/Q, balans I/Q i szum kwantyzacji.", Meter, "sdr_health", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_phase_noise", "Phase noise meter", "meters", "Mierniki", "Miernik szumu fazowego oscylatora / nadajnika w dBc/Hz w offsetach 1 / 5 / 10 / 20 kHz od nośnej.", Meter, "phase_noise", 145_500_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mtr_ssb_tx", "SSB transmitter test meter", "meters", "Mierniki", "Miernik nadajnika SSB: test dwutonowy IMD3/IMD5 (dBc), tłumienie nośnej, stosunek PEP/AVG.", Meter, "ssb_tx", 14_200_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "spectrum"),
        feat!("mtr_fm_sinad", "FM SINAD meter", "meters", "Mierniki", "Miernik czułości i jakości toru FM SINAD (dB) oraz zniekształceń THD+N z filtrem notch 1 kHz.", Meter, "sinad", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_fsk_param", "FSK parameter analyser", "meters", "Mierniki", "Automatyczny pomiar parametrów FSK: shift (Hz), prędkość symbolowa (Bd) i odstrojenie środka.", Meter, "fsk_analyser", 145_500_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, true, "spectrum"),
        feat!("mtr_nf_yfactor", "Noise figure (Y-factor) meter", "meters", "Mierniki", "Pomiar współczynnika szumów (Noise Figure dB) i temperatury szumowej metodą Y-factor (HOT/COLD + ENR).", Meter, "y_factor", 145_500_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_cw_keying", "CW keying quality meter", "meters", "Mierniki", "Miernik jakości kluczowania CW: tempo WPM, proporcja kreska/kropka, czasy narastania/opadania (ms) i chirp.", Meter, "cw_keying", 14_025_000, Cw, 400.0, 1_000.0, 2_048_000, None, true, "waveform"),
        feat!("mtr_noise_floor", "Noise floor logger", "meters", "Mierniki", "Rejestrator poziomu tła szumowego (dBFS) w funkcji czasu (min / śr. / max / percentyl 10%).", Meter, "noise_floor", 145_500_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, true, "waveform"),
        feat!("mtr_nfm_dev", "Narrowband FM deviation and CTCSS meter", "meters", "Mierniki", "Miernik szczytowej i RMS dewiacji NFM (±2.5 / ±5 kHz) oraz dewiacji tonu subakustycznego CTCSS/DCS.", Meter, "fm_dev", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_afsk_tuner", "AFSK (TNC) tone tuner", "meters", "Mierniki", "Miernik strojenia modemów AFSK/TNC: bilans poziomów MARK/SPACE (twist dB) i dokładność tonów 1200/2200 Hz.", Meter, "afsk_tuner", 144_800_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_tx_stab", "Transmitter frequency stability meter", "meters", "Mierniki", "Miernik długoterminowej stabilności nadajnika: dryft Hz/min, rozrzut peak-to-peak i estymacja Allana.", Meter, "tx_stab", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, true, "waveform"),
        feat!("mtr_papr", "Crest factor (PAPR / CCDF) meter", "meters", "Mierniki", "Miernik współczynnika szczytu PAPR (dB) oraz statystyki CCDF (0.1%, 1%, 10%) dla oceny OFDM/SSB/FM.", Meter, "papr", 100_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "gauge"),
        feat!("mtr_obw", "Occupied bandwidth meter", "meters", "Mierniki", "Miernik zajętej szerokości pasma 99% OBW oraz szerokości -26 dB wg zalecenia ITU-R SM.328.", Meter, "obw", 145_500_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mtr_glitch", "SDR stream glitch detector", "meters", "Mierniki", "Detektor ubytków próbek USB, przeskoków fazy i zacięć strumienia IQ RTL-SDR / rtl_tcp.", Meter, "glitch", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "waveform"),

        // =====================================================================
        // 15. POSZUKIWANIE ZAKŁÓCEŃ (8)
        // =====================================================================
        feat!("rfi_powerline", "Power-line noise locator", "rfi", "Poszukiwanie Zakłóceń", "Lokalizator zakłóceń energetycznych (izolatory / zasilacze impulsowe): korelacja harmonicznych 50/100 Hz (60/120 Hz).", Rfi, "powerline", 145_000_000, Am, -15_000.0, 15_000.0, 2_048_000, None, true, "waveform"),
        feat!("rfi_occupancy", "Spectrum occupancy monitor", "rfi", "Poszukiwanie Zakłóceń", "Monitor zajętości pasma (% czasu aktywności każdego kanału w widmie powyżej progu).", Rfi, "occupancy", 145_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rfi_intermod", "Intermodulation finder", "rfi", "Poszukiwanie Zakłóceń", "Wykrywacz produktów intermodulacji 3. i 5. rzędu (2f1−f2, f1+f2−f3) wśród silnych sygnałów w paśmie.", Rfi, "intermod", 145_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rfi_spur_image", "Spur and image finder", "rfi", "Poszukiwanie Zakłóceń", "Wykrywacz sygnałów lustrzanych (2·fc − f) i prążków pasożytniczych (spurs) toru odbiorczego.", Rfi, "spur_image", 145_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rfi_hopper", "Frequency-hopper analyser", "rfi", "Poszukiwanie Zakłóceń", "Analizator sygnałów FHSS: wykrywa listę odwiedzanych kanałów, szybkość przeskoków (hop/s) i czas dwell.", Rfi, "hopper", 868_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rfi_birdie", "Persistent carrier (birdie) finder", "rfi", "Poszukiwanie Zakłóceń", "Wykrywacz stałych wąskopasmowych zakłóceń (birdies / zegary CPU / przetwornice DC-DC).", Rfi, "birdie", 145_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rfi_burst", "Burst finder", "rfi", "Poszukiwanie Zakłóceń", "Detektor krótkich impulsów i paczek RF (timestamp, czas trwania ms, szerokość pasma, szczyt dB).", Rfi, "burst", 433_920_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("rfi_kurtosis", "Spectral kurtosis RFI finder", "rfi", "Poszukiwanie Zakłóceń", "Detektor zakłóceń metodą kurtozy widmowej (SK) — natychmiast wskazuje prążki nie-Gaussowskie.", Rfi, "kurtosis", 145_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 16. URZĄDZENIA SMART I RFID (12)
        // =====================================================================
        feat!("iot_em4100", "EM4100 LF RFID (125 kHz)", "smart_rfid", "Urządzenia Smart i RFID", "Dekoder transponderów i breloków LF RFID 125 kHz EM4100 (64-bit Manchester + parzystość wierszy/kolumn).", WidebandIot, "rfid", 125_000, Am, -10_000.0, 10_000.0, 1_024_000, None, true, "pulses"),
        feat!("iot_uhf_rfid", "UHF RFID reader (EPC Gen2)", "smart_rfid", "Urządzenia Smart i RFID", "Analizator zapytań czytników i odpowiedzi tagów UHF RFID EPC Gen2 (865–868 MHz PIE / FM0).", WidebandIot, "rfid", 866_300_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("iot_qi", "Qi wireless charging", "smart_rfid", "Urządzenia Smart i RFID", "Detektor nośnej i pakietów modulacji obciążenia ASK ładowarek bezprzewodowych Qi (110–205 kHz).", WidebandIot, "rfid", 140_000, Am, -15_000.0, 15_000.0, 1_024_000, None, true, "pulses"),
        feat!("iot_ook_pulse", "OOK / ASK pulse analyser", "smart_rfid", "Urządzenia Smart i RFID", "Analizator czasów impulsów i przerw OOK/ASK (histogram µs, automatyczne cięcie bitów i podgląd HEX).", WidebandIot, "ook_smart", 433_920_000, Ism433, -12_500.0, 12_500.0, 2_048_000, Some("rtl_433"), true, "pulses"),
        feat!("iot_ism_sensors", "ISM sensors", "smart_rfid", "Urządzenia Smart i RFID", "Dekoder czujników pogodowych i domowych ISM 433/868 MHz (Nexus, TFA, Prologue, Auriol, Alecto, Bresser, Oregon, EV1527).", WidebandIot, "ook_smart", 433_920_000, Ism433, -12_500.0, 12_500.0, 2_048_000, Some("rtl_433"), false, "frames"),
        feat!("iot_subghz", "Sub-GHz sensors", "smart_rfid", "Urządzenia Smart i RFID", "Uniwersalny odbiornik czujników Sub-GHz (315 / 433 / 868 / 915 MHz OOK/2-FSK, TPMS, alarmy).", WidebandIot, "ook_smart", 868_300_000, Ism433, -12_500.0, 12_500.0, 2_048_000, Some("rtl_433"), true, "pulses"),
        feat!("iot_antplus", "ANT+ sensors", "smart_rfid", "Urządzenia Smart i RFID", "Analizator czujników sportowych i rowerowych ANT+ (2457 MHz, 1 Mbps GFSK).", WidebandIot, "wireless", 2_457_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("iot_dect", "DECT cordless phones", "smart_rfid", "Urządzenia Smart i RFID", "Detektor kanałów i szczelin TDMA telefonów bezprzewodowych DECT (1880–1900 MHz).", WidebandIot, "wireless", 1_897_344_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("iot_wmbus", "Wireless M-Bus (meters)", "smart_rfid", "Urządzenia Smart i RFID", "Dekoder liczników wody/ciepła/gazu Wireless M-Bus EN 13757-4 (868.95 MHz T1/C1, 868.3 MHz S1).", WidebandIot, "wmbus", 868_950_000, Fm, -22_000.0, 22_000.0, 2_048_000, Some("rtl_433"), false, "frames"),
        feat!("iot_nfc", "NFC / RFID 13.56 MHz", "smart_rfid", "Urządzenia Smart i RFID", "Detektor nośnej 13.56 MHz oraz podnośnej 848 kHz kart ISO 14443 / ISO 15693 / NFC.", WidebandIot, "rfid", 13_560_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),
        feat!("iot_zwave", "Z-Wave", "smart_rfid", "Urządzenia Smart i RFID", "Analizator sieci automatyki domowej Z-Wave EU (868.42 / 869.85 MHz FSK/GFSK 9.6/40/100 kbps).", WidebandIot, "wmbus", 868_420_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, false, "frames"),
        feat!("iot_scada", "SCADA radio telemetry (Modbus, DNP3)", "smart_rfid", "Urządzenia Smart i RFID", "Dekoder radiowej telemetrii przemysłowej SCADA (AFSK/FSK 1200/4800/9600 Bd: ramki Modbus RTU i DNP3).", CommsPaging, "scada", 450_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 17. MESH I LORA (17 — pełna lista!)
        // =====================================================================
        feat!("mesh_lorawan", "LoRaWAN", "mesh_lora", "Mesh i LoRa", "Detektor chirpów CSS i parser ramek LoRaWAN EU868 (868.1 / 868.3 / 868.5 MHz, SF7–SF12).", WidebandIot, "lora", 868_100_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_lrfhss", "LR-FHSS", "mesh_lora", "Mesh i LoRa", "Analizator przeskoków wąskopasmowych LoRaWAN LR-FHSS (DR8–DR11, EU868).", WidebandIot, "lora", 868_100_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_meshtastic", "Meshtastic", "mesh_lora", "Mesh i LoRa", "Odbiornik sieci mesh Meshtastic EU_868 (869.525 MHz, LongFast SF11 BW250, Sync 0x2B).", WidebandIot, "lora", 869_525_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_meshcore", "MeshCore", "mesh_lora", "Mesh i LoRa", "Odbiornik pakietów LoRa sieci MeshCore (869.525 / 869.618 MHz, SF10/SF11).", WidebandIot, "lora", 869_618_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_zigbee", "Zigbee / 802.15.4", "mesh_lora", "Mesh i LoRa", "Analizator kanałów O-QPSK IEEE 802.15.4 / Zigbee (2405–2480 MHz oraz Sub-GHz 868.3 MHz).", WidebandIot, "wireless", 868_300_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_whart", "WirelessHART", "mesh_lora", "Mesh i LoRa", "Analizator przemysłowej sieci mesh TDMA/FHSS WirelessHART (IEEE 802.15.4 2.4 GHz).", WidebandIot, "wireless", 2_405_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_thread", "Thread", "mesh_lora", "Mesh i LoRa", "Analizator kanałów i aktywności sieci IPv6/6LoWPAN Thread / Matter (802.15.4).", WidebandIot, "wireless", 2_405_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_halow", "Wi-Fi HaLow (802.11ah)", "mesh_lora", "Mesh i LoRa", "Analizator podnośnych OFDM Sub-GHz Wi-Fi HaLow IEEE 802.11ah (863–868 MHz EU, 1/2 MHz).", WidebandIot, "wireless", 865_500_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_sidewalk", "Amazon Sidewalk", "mesh_lora", "Mesh i LoRa", "Detektor transmisji CSS/FSK sieci Amazon Sidewalk (902–928 MHz).", WidebandIot, "lora", 902_200_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_wisun", "Wi-SUN FAN", "mesh_lora", "Mesh i LoRa", "Analizator sieci energetycznej Smart Grid Wi-SUN FAN (IEEE 802.15.4g SUN-FSK 863–870 MHz).", WidebandIot, "wmbus", 863_100_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_lora_raw", "LoRa (raw)", "mesh_lora", "Mesh i LoRa", "Surowy demodulator chirpów CSS LoRa z wyborem SF7–SF12, BW 62.5–500 kHz i własnego Sync Word.", WidebandIot, "lora", 868_100_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_sigfox", "Sigfox", "mesh_lora", "Mesh i LoRa", "Detektor ultra-wąskopasmowych ramek Sigfox UNB DBPSK 100 bps (868.0–868.2 MHz).", WidebandIot, "sigfox", 868_130_000, Data, -5_000.0, 5_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_lorawan_all", "LoRaWAN (all channels)", "mesh_lora", "Mesh i LoRa", "Wielokanałowy monitor wszystkich 8 kanałów LoRaWAN EU868 (867.1–868.5 MHz) jednocześnie.", WidebandIot, "lora", 867_800_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_reticulum", "Reticulum (RNode)", "mesh_lora", "Mesh i LoRa", "Detektor pakietów sieci bezserwerowej Reticulum RNode LoRa (433 / 868 MHz).", WidebandIot, "lora", 867_200_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_mioty", "mioty", "mesh_lora", "Mesh i LoRa", "Analizator podpakietów telegram splitting TS-UNB standardu ETSI mioty (868.08 / 868.18 MHz).", WidebandIot, "sigfox", 868_130_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_lora_433", "LoRa 433 MHz (ISM)", "mesh_lora", "Mesh i LoRa", "Odbiornik pakietów LoRa CSS w paśmie 433.775 / 433.920 MHz.", WidebandIot, "lora", 433_775_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("mesh_helium", "Helium / IoT LoRa beacons", "mesh_lora", "Mesh i LoRa", "Monitor beaconów i pakietów Proof-of-Coverage sieci LoRaWAN IoT (868 MHz).", WidebandIot, "lora", 868_300_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 18. CUBESATY I MAŁE SATELITY (20)
        // =====================================================================
        feat!("cs_geoscan", "Geoscan", "cubesats", "CubeSaty i Małe Satelity", "Dekoder telemetrii i obrazów satelitów Geoscan-Edelveis / StratoSat (436.2 MHz, 9600 GFSK).", WidebandIot, "cubesat", 436_200_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_lucky7", "Lucky-7", "cubesats", "CubeSaty i Małe Satelity", "Dekoder ramek GFSK 4800 bps czeskiego CubeSata Lucky-7 (437.525 MHz).", WidebandIot, "cubesat", 437_525_000, Fm, -8_000.0, 8_000.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_spino", "Spino", "cubesats", "CubeSaty i Małe Satelity", "Dekoder telemetrii i digipeatera AMSAT-F Spino (435.310 MHz).", WidebandIot, "cubesat", 435_310_000, Fm, -8_000.0, 8_000.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_erminaz", "Erminaz", "cubesats", "CubeSaty i Małe Satelity", "Dekoder CubeSatów AMSAT-DL Erminaz (435.775 MHz GMSK / LoRa).", WidebandIot, "cubesat", 435_775_000, Fm, -10_000.0, 10_000.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_qo100", "QO-100", "cubesats", "CubeSaty i Małe Satelity", "Monitor transpondera geostacjonarnego Es'hail-2 / QO-100 NB (10489.5–10490.0 MHz / LNB IF 739.5 MHz).", WidebandIot, "cubesat", 739_550_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "spectrum"),
        feat!("cs_doppler_log", "Satellite Doppler curve logger", "cubesats", "CubeSaty i Małe Satelity", "Rejestrator krzywej Dopplera (Hz/s) przelotu satelity LEO — wyznacza moment TCA i estymuje wysokość orbity!", WidebandIot, "cubesat", 436_800_000, Usb, -6_000.0, 6_000.0, 2_048_000, None, true, "waveform"),
        feat!("cs_telemetry", "CubeSat telemetry", "cubesats", "CubeSaty i Małe Satelity", "Uniwersalny dekoder telemetrii CubeSat (AX.25 1200 AFSK / 9600 G3RUH FSK, BPSK 1200, CW beacon).", WidebandIot, "cubesat", 436_800_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_ax100_m5", "AX100 Mode 5", "cubesats", "CubeSaty i Małe Satelity", "Dekoder transceiverów GomSpace NanoCom AX100 Mode 5 (ASM+Golay+Reed-Solomon, 4800/9600 GFSK).", WidebandIot, "cubesat", 437_250_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_ax100_m6", "AX100 Mode 6", "cubesats", "CubeSaty i Małe Satelity", "Dekoder GomSpace AX100 Mode 6 (HDLC/G3RUH + Reed-Solomon, 4800/9600 GFSK).", WidebandIot, "cubesat", 437_250_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_usp", "USP", "cubesats", "CubeSaty i Małe Satelity", "Dekoder Unified SPUTNIX Protocol (USP — 2400/4800/9600 GFSK + Viterbi/RS).", WidebandIot, "cubesat", 436_070_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_ngham", "NGHam", "cubesats", "CubeSaty i Małe Satelity", "Dekoder protokołu Next Generation Amateur Radio Packet (NGHam 1200/9600 GFSK).", WidebandIot, "cubesat", 437_000_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_u482c", "U482C", "cubesats", "CubeSaty i Małe Satelity", "Dekoder ramek GomSpace NanoCom U482C (4800 GFSK + RS).", WidebandIot, "cubesat", 437_405_000, Fm, -10_000.0, 10_000.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_beesat", "BEESAT / Mobitex", "cubesats", "CubeSaty i Małe Satelity", "Dekoder satelitów TU Berlin BEESAT (435.950 MHz, 4800/9600 GMSK Mobitex-NX).", WidebandIot, "cubesat", 435_950_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("satdump"), false, "frames"),
        feat!("cs_zombie", "Zombie satellites", "cubesats", "CubeSaty i Małe Satelity", "Monitor historycznych 'martwych' satelitów budzących się w słońcu (LES-1, Transit 5B-5, AMSAT-OSCAR 7).", WidebandIot, "cubesat", 136_650_000, Usb, -4_000.0, 4_000.0, 2_048_000, None, true, "waveform"),
        feat!("cs_what_sat", "What satellite is this?", "cubesats", "CubeSaty i Małe Satelity", "Identyfikator nieznanego satelity na podstawie częstotliwości, tempa dryftu Dopplera i modulacji.", WidebandIot, "cubesat", 436_500_000, Usb, -12_000.0, 12_000.0, 2_048_000, None, true, "waveform"),
        feat!("cs_tdrs", "TDRS carriers", "cubesats", "CubeSaty i Małe Satelity", "Detektor nośnych i wiązek komunikacyjnych satelitów NASA TDRS (S-Band 2200–2290 MHz).", WidebandIot, "cubesat", 2_211_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cs_tiangong", "Tiangong / Shenzhou carriers", "cubesats", "CubeSaty i Małe Satelity", "Monitor nośnych łączności i telemetrii chińskiej stacji kosmicznej Tiangong / Shenzhou (S-Band / UHF).", WidebandIot, "cubesat", 2_280_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cs_iss", "Space station", "cubesats", "CubeSaty i Małe Satelity", "Pakiet nasłuchu ISS (145.800 głos/SSTV, 145.825 APRS, 437.800 przemiennik cross-band).", WidebandIot, "cubesat", 145_800_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("cs_lora_sat", "LoRa satellites", "cubesats", "CubeSaty i Małe Satelity", "Odbiornik satelitów TinyGS / FossaSat / Norby nadających telemetrię LoRa CSS (436.7 MHz).", WidebandIot, "lora", 436_703_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cs_psk_exp", "PSK demodulator (experimental)", "cubesats", "CubeSaty i Małe Satelity", "Eksperymentalny demodulator BPSK/QPSK Costas Loop z wykresem konstelacji i odzyskiem symboli.", WidebandIot, "cubesat", 436_800_000, Usb, -6_000.0, 6_000.0, 2_048_000, None, true, "constellation"),

        // =====================================================================
        // 19. POSZUKIWANIE I RATOWNICTWO (5)
        // =====================================================================
        feat!("sar_cospas", "COSPAS-SARSAT 406 MHz", "sar", "Poszukiwanie i Ratownictwo", "Dekoder radioboi ratunkowych EPIRB/ELT/PLB 406.025–406.040 MHz (400 bps BPSK Manchester, kod kraju MID i ID).", NavRadar, "cospas", 406_025_000, Fm, -12_000.0, 12_000.0, 2_048_000, None, false, "frames"),
        feat!("sar_argos", "Argos", "sar", "Poszukiwanie i Ratownictwo", "Detektor i analizator nadajników telemetrycznych i boi oceanicznych systemu Argos (401.650 MHz 400 bps BPSK).", NavRadar, "cospas", 401_650_000, Fm, -12_000.0, 12_000.0, 2_048_000, None, false, "frames"),
        feat!("sar_goes_dcs", "GOES DCS", "sar", "Poszukiwanie i Ratownictwo", "Dekoder kanałów Data Collection System (GOES DCS 1679.7–1680.1 MHz, 300/1200 bps Manchester BPSK).", NavRadar, "cospas", 1_679_900_000, Usb, -4_000.0, 4_000.0, 2_048_000, None, false, "frames"),
        feat!("sar_hrdcp", "Meteosat HRDCP", "sar", "Poszukiwanie i Ratownictwo", "Analizator kanałów stacji telemetrycznych Meteosat HRDCP (1675.2–1675.9 MHz, 100 bps BPSK).", NavRadar, "cospas", 1_675_500_000, Usb, -4_000.0, 4_000.0, 2_048_000, None, false, "frames"),
        feat!("sar_elt121", "ELT 121.5 MHz", "sar", "Poszukiwanie i Ratownictwo", "Wykrywacz analogowego sygnału ratunkowego ELT 121.5 MHz (przemiatanie 1600→300 Hz, 2–4 Hz).", NavRadar, "elt121", 121_500_000, Am, -4_500.0, 4_500.0, 2_048_000, None, true, "waveform"),

        // =====================================================================
        // 20. KRÓTKOFALARSTWO - SŁABE SYGNAŁY (18)
        // =====================================================================
        feat!("ws_qrss", "QRSS grabber", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Rejestrator ultra-powolnej telegrafii QRSS (kropki 3–60 s) ze spektrogramem wysokiej rozdzielczości.", HfModes, "qrss", 10_140_000, Usb, 1_200.0, 1_800.0, 2_048_000, None, true, "image"),
        feat!("ws_dfcw", "DFCW grabber", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Rejestrator dwuczęstotliwościowej powolnej telegrafii DFCW (shift 2–10 Hz).", HfModes, "qrss", 10_140_000, Usb, 1_200.0, 1_800.0, 2_048_000, None, true, "image"),
        feat!("ws_fsk441", "FSK441", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder odbić meteorowych FSK441 (4-FSK 441 Bd, pasmo 2m 144.370 MHz).", HfModes, "weak_sig", 144_370_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_jt6m", "JT6M", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder emisji 6m meteor/Es JT6M (44 tony, 21.5 Bd, 50.230 MHz).", HfModes, "weak_sig", 50_230_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_eme", "Moon echo (EME) test", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Tester ech księżycowych EME (~2.5 s opóźnienie okrążenia Ziemia–Księżyc–Ziemia + kompensacja Dopplera).", ScienceWeather, "meteor", 144_120_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), true, "waveform"),
        feat!("ws_aurora", "Aurora / Es / TEP beacons", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Monitor radiolatarni VHF/UHF z pomiarem rozmycia widmowego (Aurora Doppler spread) i Es/TEP.", ScienceWeather, "fading", 144_400_000, Cw, 200.0, 1_500.0, 2_048_000, None, true, "spectrum"),
        feat!("ws_iscat", "ISCAT", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder emisji 42-tonowej ISCAT-A/B dla rozpraszania jonosferycznego i meteorowego (6m/2m).", HfModes, "weak_sig", 50_260_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_pi4", "PI4", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder cyfrowych radiolatarni nowej generacji PI4 (4-FSK 6 Bd, cykl 60 s).", HfModes, "weak_sig", 144_471_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("ws_ft8", "FT8", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Wbudowany dekoder FT8 (cykle 15 s UTC zsynchronizowane z pool.ntp.org, LDPC + Mapa QTH).", HfModes, "weak_sig", 14_074_000, Ft8, 200.0, 3_000.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_ft4", "FT4", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Wbudowany dekoder zawodniczy FT4 (cykle 7.5 s UTC zsynchronizowane z pool.ntp.org + Mapa QTH).", HfModes, "weak_sig", 14_080_000, Ft4, 200.0, 3_000.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_ft2", "FT2", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Szybki profil 4-GFSK FT2 (cykle 3.75 s UTC, synchronizacja pool.ntp.org).", HfModes, "weak_sig", 14_080_000, Usb, 200.0, 3_000.0, 2_048_000, None, false, "frames"),
        feat!("ws_wspr", "WSPR", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder beaconów propagacyjnych WSPR (4-FSK 1.4648 Hz, cykle 2-minutowe UTC, raporty SNR i lokatory).", HfModes, "weak_sig", 14_095_600, Wspr, 1_300.0, 1_700.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_jt65", "JT65", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder 65-tonowej emisji słabosygnałowej JT65A/B/C (cykle 60 s UTC, EME/HF).", HfModes, "weak_sig", 14_076_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_jt9", "JT9", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder ultra-wąskopasmowej emisji 9-FSK JT9 (15.6 Hz szerokości, cykle 60 s UTC).", HfModes, "weak_sig", 14_078_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_q65", "Q65", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder Q65 (65-tonowy q-ary RA, podtryby 15A/30A/60A — EME, tropo, rozpraszanie jonosferyczne).", HfModes, "weak_sig", 50_275_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_fst4", "FST4", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder FST4 / FST4W (4-GFSK LF/MF 2200m / 630m, cykle 15–1800 s UTC).", HfModes, "weak_sig", 474_200, Usb, 200.0, 2_800.0, 1_024_000, Some("wsjtx"), false, "frames"),
        feat!("ws_msk144", "MSK144", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder odbić meteorowych MSK144 (2000 Bd MSK, krótkie paczki 72 ms na 6m/2m).", HfModes, "weak_sig", 144_360_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),
        feat!("ws_jt4", "JT4", "ham_weak", "Krótkofalarstwo - Słabe Sygnały", "Dekoder 4-FSK JT4A–G dla pasm mikrofalowych (1.2–10 GHz) i EME.", HfModes, "weak_sig", 1_296_065_000, Usb, 200.0, 2_800.0, 2_048_000, Some("wsjtx"), false, "frames"),

        // =====================================================================
        // 21. SATELITY MOBILNE I DANYCH (16)
        // =====================================================================
        feat!("sm_inmarsat_c", "Inmarsat-C", "sat_mobile", "Satelity Mobilne i Danych", "Dekoder morskich komunikatów EGC/SafetyNET Inmarsat-C (1537–1544 MHz, 1200 sps BPSK).", WidebandIot, "sat_mob", 1_541_450_000, Usb, -4_000.0, 4_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sm_inmarsat_aero", "Inmarsat Aero", "sat_mobile", "Satelity Mobilne i Danych", "Dekoder lotniczego łącza satelitarnego Inmarsat Classic Aero (600/1200/10500 bps OQPSK, 1545 MHz).", WidebandIot, "sat_mob", 1_545_100_000, Usb, -8_000.0, 8_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sm_iridium", "Iridium", "sat_mobile", "Satelity Mobilne i Danych", "Detektor i analizator paczek TDMA/QPSK satelitów LEO Iridium (1616–1626.5 MHz, Ring Alert 1626.27 MHz).", WidebandIot, "sat_mob", 1_626_270_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),
        feat!("sm_orbcomm", "Orbcomm", "sat_mobile", "Satelity Mobilne i Danych", "Dekoder kanałów SDPSK 4800 bps satelitów VHF Orbcomm (137.2–137.8 MHz).", WidebandIot, "sat_mob", 137_460_000, Fm, -8_000.0, 8_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sm_thuraya", "Thuraya", "sat_mobile", "Satelity Mobilne i Danych", "Analizator kanałów satelitarnej telefonii geostacjonarnej Thuraya L-Band (1525–1559 MHz).", WidebandIot, "sat_mob", 1_540_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_globalstar", "Globalstar", "sat_mobile", "Satelity Mobilne i Danych", "Detektor wiązek CDMA/QPSK satelitów LEO Globalstar (S-Band 2483.5–2500 MHz).", WidebandIot, "sat_mob", 2_491_750_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_uhf_skimmer", "UHF SATCOM skimmer", "sat_mobile", "Satelity Mobilne i Danych", "Wielokanałowy monitor aktywności transponderów UHF SATCOM (240–270 MHz — automatyczne wykrywanie nośnych).", Rfi, "occupancy", 255_550_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_fleet_bc", "Fleet Broadcast (UHF SATCOM)", "sat_mobile", "Satelity Mobilne i Danych", "Analizator kanałów rozgłoszeniowych UHF SATCOM Fleet Broadcast (243–270 MHz, 1200/2400 bps BPSK).", WidebandIot, "sat_mob", 250_550_000, Usb, -6_000.0, 6_000.0, 2_048_000, None, true, "constellation"),
        feat!("sm_thuraya_gmr1", "Thuraya GMR-1 channels", "sat_mobile", "Satelity Mobilne i Danych", "Skaner kanałów kontrolnych BCCH/FCCH standardu ETSI GMR-1 (π/4-CQPSK 23.4 ksps).", WidebandIot, "sat_mob", 1_542_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),
        feat!("sm_starlink", "Starlink detector", "sat_mobile", "Satelity Mobilne i Danych", "Detektor beaconów i nośnych Starlink (11.325 GHz / przez konwerter Ku-LNB na IF 1575 MHz).", Rfi, "birdie", 1_575_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_oneweb", "OneWeb detector", "sat_mobile", "Satelity Mobilne i Danych", "Detektor przelotów i nośnych konstelacji LEO OneWeb (Ku-LNB IF).", Rfi, "birdie", 1_550_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_tsikada", "Tsikada / Parus", "sat_mobile", "Satelity Mobilne i Danych", "Detektor nawigacyjnych sygnałów VHF 150 MHz satelitów Tsikada / Parus (faza + Doppler).", WidebandIot, "cubesat", 149_970_000, Usb, -4_000.0, 4_000.0, 2_048_000, None, true, "waveform"),
        feat!("sm_gonets", "Gonets", "sat_mobile", "Satelity Mobilne i Danych", "Analizator kanałów VHF/UHF systemu satelitarnego Gonets-M (387–390 MHz).", WidebandIot, "sat_mob", 388_500_000, Fm, -15_000.0, 15_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_tiantong", "Tiantong signalling", "sat_mobile", "Satelity Mobilne i Danych", "Analizator kanałów sygnalizacyjnych chińskiego systemu satelitarnego Tiantong-1 (S-Band 2170–2200 MHz).", WidebandIot, "sat_mob", 2_185_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("sm_inmarsat_all", "Inmarsat (all carriers)", "sat_mobile", "Satelity Mobilne i Danych", "Szerokopasmowy skaner wszystkich nośnych Inmarsat L-Band (1525–1559 MHz: Aero, STD-C, BGAN).", Rfi, "occupancy", 1_542_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "spectrum"),
        feat!("sm_inmarsat_bgan", "Inmarsat BGAN", "sat_mobile", "Satelity Mobilne i Danych", "Analizator kanałów 200 kHz 16-QAM / QPSK systemu Inmarsat-4 BGAN (1525–1559 MHz).", WidebandIot, "sat_mob", 1_536_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),

        // =====================================================================
        // 22. KRÓTKOFALARSTWO - OBRAZ I DANE (2)
        // =====================================================================
        feat!("hi_sstv", "SSTV", "ham_img", "Krótkofalarstwo - Obraz i Dane", "Wbudowany dekoder obrazów SSTV (Martin M1/M2, Scottie S1/S2, Robot 8/36, PD120 / ISS) z galerią PNG.", ScienceWeather, "sstv", 14_230_000, Sstv, 200.0, 2_800.0, 2_048_000, None, false, "image"),
        feat!("hi_hamdrm", "HamDRM", "ham_img", "Krótkofalarstwo - Obraz i Dane", "Analizator i dekoder cyfrowego przesyłu obrazów KF HamDRM / EasyPal (OFDM 2.3 kHz).", HfModes, "hf_data", 14_233_000, Usb, 200.0, 2_800.0, 2_048_000, Some("dream"), true, "constellation"),

        // =====================================================================
        // 23. KRÓTKOFALARSTWO - MOWA I PAKIETY (11)
        // =====================================================================
        feat!("hv_simplex_fm", "Simplex FM", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Amatorski simplex NFM (2m 145.500 / 70cm 433.500 MHz) z pomiarem dewiacji i CTCSS/DCS.", CommsPaging, "analog_voice", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("hv_cats", "CATS", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Analizator amatorskiego standardu telemetrii i digipeatingu CATS (Communication and Telemetry Standard, 433/915 MHz FSK).", WidebandIot, "wmbus", 433_500_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),
        feat!("hv_freedv", "FreeDV", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Cyfrowa mowa krótkofalarska FreeDV (700D/700E/1600/2020 Codec2, USB 2.6 kHz).", CommsPaging, "dv_auto", 14_236_000, FreeDv, 200.0, 2_800.0, 2_048_000, Some("codec2"), false, "frames"),
        feat!("hv_m17", "M17", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Wbudowany dekoder otwartego standardu M17 4FSK (Codec2 3200 + LSF/LICH znaki SRC/DST).", CommsPaging, "dv_auto", 438_800_000, M17, -6_250.0, 6_250.0, 2_048_000, Some("codec2"), false, "frames"),
        feat!("hv_dstar", "D-STAR", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Wbudowany dekoder Icom D-STAR GMSK (AMBE 2400 + Slow Data znaki i tekst).", CommsPaging, "dv_auto", 438_800_000, DStar, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("hv_ysf", "Yaesu Fusion", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Wbudowany dekoder Yaesu System Fusion C4FM (DN/VW AMBE+2 + znaki i GPS).", CommsPaging, "dv_auto", 438_800_000, Ysf, -6_250.0, 6_250.0, 2_048_000, Some("dsd_fme"), false, "frames"),
        feat!("hv_aprs", "APRS (AFSK)", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Wbudowany dekoder APRS 1200 Bd Bell 202 (144.800 MHz EU) z automatycznym nanoszeniem stacji na Mapę.", CommsPaging, "aprs", 144_800_000, Aprs, -6_250.0, 6_250.0, 2_048_000, Some("direwolf"), false, "frames"),
        feat!("hv_lora_aprs", "LoRa APRS", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Odbiornik amatorskiego LoRa APRS (433.775 MHz, SF12 BW125, EU standard).", WidebandIot, "lora", 433_775_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("hv_meshcom", "MeshCom", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Odbiornik amatorskiej sieci kryzysowej OE/DL MeshCom 4.0 LoRa (433.175 MHz).", WidebandIot, "lora", 433_175_000, Am, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("hv_ham_rep", "Ham FM repeaters", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Monitor przemienników amatorskich 2m/70cm z detekcją tonu otwarcia 1750 Hz, CTCSS i roger-beep.", NavRadar, "tones", 145_700_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("hv_hf_pkt300", "HF packet 300 Bd", "ham_voice", "Krótkofalarstwo - Mowa i Pakiety", "Dekoder pakietów AX.25 / APRS KF 300 Bd AFSK (shift 200 Hz, 10.1476 / 14.103 MHz).", HfModes, "fsk", 10_147_600, Usb, 200.0, 2_800.0, 2_048_000, Some("direwolf"), false, "frames"),

        // =====================================================================
        // 24. ŻEGLUGA (7)
        // =====================================================================
        feat!("mar_ais", "AIS", "maritime", "Żegluga", "Wbudowany dekoder statków AIS (161.975 / 162.025 MHz, 9600 bps GMSK/FM NRZI + HDLC CRC-16, nazwy, kursy i Mapa).", NavRadar, "ais", 161_975_000, Ais, -12_500.0, 12_500.0, 2_048_000, Some("ais_catcher"), false, "frames"),
        feat!("mar_vdes", "VDES", "maritime", "Żegluga", "Analizator nowej generacji łączności morskiej VHF Data Exchange System (161.825–162.025 MHz π/4-QPSK).", NavRadar, "ais", 161_850_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ais_catcher"), true, "constellation"),
        feat!("mar_navtex", "NAVTEX", "maritime", "Żegluga", "Dekoder morskich ostrzeżeń nawigacyjnych i pogodowych NAVTEX (518 kHz EN / 490 kHz lokalne, 100 Bd SITOR-B).", NavRadar, "navtex", 518_000, Usb, 200.0, 2_500.0, 1_024_000, Some("fldigi"), false, "frames"),
        feat!("mar_dsc", "DSC", "maritime", "Żegluga", "Dekoder cyfrowego wywołania selektywnego DSC (VHF Ch70 156.525 MHz 1200 Bd oraz KF 2187.5 kHz 100 Bd).", NavRadar, "dsc", 156_525_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("mar_wefax", "Weather fax", "maritime", "Żegluga", "Odbiornik map pogodowych HF Weather Fax (WEFAX 120 LPM, IOC 576, 1500–2300 Hz — np. DDH47 3855/7880 kHz).", NavRadar, "wefax", 7_880_000, Usb, 1_100.0, 2_600.0, 2_048_000, Some("fldigi"), true, "image"),
        feat!("mar_vhf", "Marine VHF", "maritime", "Żegluga", "Odbiornik kanałów morskich VHF 156–162 MHz (Ch16 ratunkowy 156.800 MHz + pomiar dewiacji).", CommsPaging, "analog_voice", 156_800_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "metrics"),
        feat!("mar_atis", "ATIS (inland waterways)", "maritime", "Żegluga", "Dekoder sygnalizacji identyfikacyjnej żeglugi śródlądowej ATIS (1200 bps FFSK po zwolnieniu PTT).", NavRadar, "atis", 156_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 25. NAWIGACJA (6)
        // =====================================================================
        feat!("gnss_main", "GNSS", "navigation", "Nawigacja", "Monitor widma i C/N0 sygnałów satelitarnych GPS L1 / Galileo E1 / GLONASS (1575.42 MHz, wymaga aktywnej anteny + Bias-Tee).", NavRadar, "gnss", 1_575_420_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("gnss_dgps", "DGPS beacon", "navigation", "Nawigacja", "Dekoder morskich stacji różnicowych DGPS LF/MF (283.5–325 kHz, 100/200 bps MSK, ramki RTCM SC-104).", NavRadar, "dgps", 301_500, Usb, 200.0, 2_000.0, 1_024_000, None, false, "frames"),
        feat!("gnss_jam", "GNSS interference detector", "navigation", "Nawigacja", "Wykrywacz zagłuszania (jamming CW/chirp) i anomalii mocy w paśmie GPS/Galileo L1 1575.42 MHz.", Rfi, "kurtosis", 1_575_420_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("gnss_navic", "NavIC", "navigation", "Nawigacja", "Monitor nośnej i widma indyjskiego systemu nawigacji satelitarnej NavIC / IRNSS (L5 1176.45 / S-Band 2492 MHz).", NavRadar, "gnss", 1_176_450_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("gnss_sbas", "SBAS", "navigation", "Nawigacja", "Monitor korekcji satelitarnych EGNOS / WAAS / MSAS SBAS na 1575.42 MHz.", NavRadar, "gnss", 1_575_420_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("gnss_rtk", "RTK radio (RTCM3)", "navigation", "Nawigacja", "Dekoder radiomodemów geodezyjnych RTK UHF (430–470 MHz, 4800/9600/19200 GMSK/4FSK, nagłówki 0xD3 RTCM3).", NavRadar, "rtcm3", 458_500_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 26. MONITORING KF (8)
        // =====================================================================
        feat!("hfm_efr", "EFR teleswitch", "hf_monitoring", "Monitoring KF", "Dekoder europejskiego systemu sterowania taryfami energetycznymi EFR Teleswitch (129.1 / 139.0 kHz, 200 Bd FSK).", ScienceWeather, "efr", 129_100, Usb, 200.0, 2_000.0, 1_024_000, None, false, "frames"),
        feat!("hfm_uvb76", "UVB-76 buzzer monitor", "hf_monitoring", "Monitoring KF", "Monitor stacji 'The Buzzer' (4625 kHz USB): licznik impulsów brzęczyka (~25/min) i alarm przerwania głosem!", ScienceWeather, "uvb76", 4_625_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "waveform"),
        feat!("hfm_vlf_msk", "VLF MSK transmitter monitor", "hf_monitoring", "Monitoring KF", "Monitor wojskowych nadajników VLF MSK (16–60 kHz: DHO38 23.4 kHz, NAA 24.0 kHz, HWU, GQD — moc i faza).", ScienceWeather, "supersid", 23_400, Usb, 100.0, 2_000.0, 1_024_000, None, true, "waveform"),
        feat!("hfm_datawell", "Datawell Buoy HF Link", "hf_monitoring", "Monitoring KF", "Analizator boi falowych Datawell Waverider (27–40 MHz FSK — pomiar wysokości i okresu fal).", ScienceWeather, "fading", 27_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("hfm_shortwave", "Shortwave", "hf_monitoring", "Monitoring KF", "Zaawansowany nasłuch fal krótkich z analizatorem zaników, SAM PLL i klasyfikatorem modulacji.", ScienceWeather, "fading", 6_070_000, Sam, -4_500.0, 4_500.0, 2_048_000, None, true, "waveform"),
        feat!("hfm_waveform_id", "HF waveform ID", "hf_monitoring", "Monitoring KF", "Automatyczna identyfikacja sygnałów KF (FSK, MFSK, PSK, OFDM, STANAG, MIL-STD, Link-11, ALE, radar OTH).", HfModes, "classifier", 7_100_000, Usb, 100.0, 3_400.0, 2_048_000, None, true, "spectrum"),
        feat!("hfm_beacons", "HF beacons", "hf_monitoring", "Monitoring KF", "Monitor międzynarodowych radiolatarni KF (IBP 14.100 / 18.110 / 21.150 / 24.930 / 28.200 MHz).", ScienceWeather, "propagation", 14_100_000, Cw, 400.0, 1_000.0, 2_048_000, None, true, "waveform"),
        feat!("hfm_hfgcs", "HFGCS / HF voice", "hf_monitoring", "Monitoring KF", "Monitor kanałów głosowych HFGCS (4724 / 6739 / 8992 / 11175 / 15016 kHz USB) z detekcją aktywności mowy.", Meter, "ptt_duty", 11_175_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "waveform"),

        // =====================================================================
        // 27. ODBIORNIKI I ANALIZATORY (4)
        // =====================================================================
        feat!("rx_workbench", "Signal workbench", "receivers", "Odbiorniki i Analizatory", "Kompleksowe laboratorium sygnału: jednoczesny pomiar mocy, OBW, PAPR, odstrojenia, konstelacji i obwiedni.", Meter, "workbench", 145_500_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),
        feat!("rx_general", "General receiver", "receivers", "Odbiorniki i Analizatory", "Uniwersalny odbiornik szerokozakresowy (50 Hz – 6 GHz) z pełną kontrolą filtrów, AGC i pomiarami.", Meter, "carrier_acc", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "gauge"),
        feat!("rx_spec_explorer", "Spectrum explorer", "receivers", "Odbiorniki i Analizatory", "Eksplorator widma z automatyczną listą wykrytych szczytów, ich szerokości, SNR i zajętości.", Rfi, "occupancy", 145_000_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("rx_spec_analyser", "Spectrum analyser", "receivers", "Odbiorniki i Analizatory", "Analizator widma z max-hold, uśrednianiem, znacznikami delta-F / delta-dB oraz pomiarem OBW i szumu.", Meter, "obw", 145_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 28. TELEGRAFIA KF I FSK (17)
        // =====================================================================
        feat!("tel_stanag4481", "STANAG 4481 FSK", "hf_fsk", "Telegrafia KF i FSK", "Dekoder wojskowej telegrafii NATO STANAG 4481 FSK (75 Bd, shift 850 Hz, ITA2/ITA5).", HfModes, "fsk", 6_500_000, Usb, 200.0, 3_000.0, 2_048_000, None, false, "frames"),
        feat!("tel_piccolo", "Piccolo Mk VI", "hf_fsk", "Telegrafia KF i FSK", "Dekoder dyplomatycznego MFSK Piccolo Mk VI (6 / 12 tonów, 10 Bd).", HfModes, "mfsk", 8_000_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_coquelet8", "Coquelet-8", "hf_fsk", "Telegrafia KF i FSK", "Dekoder 8-tonowego MFSK Coquelet-8 (13.33 / 26.67 Bd, FEC).", HfModes, "mfsk", 8_000_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_cis3650", "CIS-36-50 / 50-50 (BEE)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder FSK CIS-36-50 / CIS-50-50 BEE (36/50 Bd, shift 200/250/500 Hz).", HfModes, "fsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_cis14", "CIS-14", "hf_fsk", "Telegrafia KF i FSK", "Analizator i dekoder telegrafii KF CIS-14 (multi-tone FSK).", HfModes, "mfsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_cis12", "CIS-12 (MS5)", "hf_fsk", "Telegrafia KF i FSK", "Analizator 12-kanałowego modemu KF PSK/OFDM CIS-12 (MS5, 120 Bd).", HfModes, "hf_data", 8_000_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tel_cis36", "CIS-36 (MFSK)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder wielotonowego modemu MFSK CIS-36.", HfModes, "mfsk", 8_000_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_cis_ofdm", "CIS OFDM HDR", "hf_fsk", "Telegrafia KF i FSK", "Analizator szerokopasmowego modemu OFDM CIS HDR (podnośne, okres symbolu, SNR).", HfModes, "hf_data", 8_000_000, Usb, 200.0, 3_200.0, 2_048_000, None, true, "spectrum"),
        feat!("tel_cis128", "CIS-128", "hf_fsk", "Telegrafia KF i FSK", "Analizator transmisji wielonośnej CIS-128 (AT3004D / 12-ton).", HfModes, "hf_data", 8_000_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tel_cis3000", "CIS-3000", "hf_fsk", "Telegrafia KF i FSK", "Analizator szybkiego modemu KF CIS-3000 (2400/3000 bps PSK).", HfModes, "hf_data", 8_000_000, Usb, 200.0, 3_200.0, 2_048_000, None, true, "constellation"),
        feat!("tel_fsk_modems", "FSK modems (Bell 103, V.21, V.23, Bell 202)", "hf_fsk", "Telegrafia KF i FSK", "Uniwersalny dekoder modemów FSK: Bell 103 (300 Bd), ITU V.21 (300 Bd), V.23 (1200 Bd), Bell 202 (1200 Bd).", HfModes, "fsk", 14_080_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_xpa", "XPA (10 / 20 Bd)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder wielotonowych wiadomości numerycznych XPA Polytone (10 / 20 Bd MFSK).", HfModes, "mfsk", 9_100_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_xpa2", "XPA2", "hf_fsk", "Telegrafia KF i FSK", "Dekoder wielotonowych wiadomości XPA2 (7.56 Bd MFSK, 16 tonów).", HfModes, "mfsk", 9_100_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_crowd36", "CROWD36", "hf_fsk", "Telegrafia KF i FSK", "Dekoder 32-tonowego MFSK CROWD36 (40 Bd, korekcja i detekcja grup).", HfModes, "mfsk", 8_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_f01", "FSK200/500 (F01)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder FSK 200 Bd / shift 500 Hz (Enigma F01).", HfModes, "fsk", 7_000_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("tel_f06", "FSK200/1000 (F06, F06a)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder FSK 200 Bd / shift 1000 Hz (Enigma F06 / F06a).", HfModes, "fsk", 7_000_000, Usb, 200.0, 3_000.0, 2_048_000, None, false, "frames"),
        feat!("tel_gw_fsk", "GW FSK (100 Bd)", "hf_fsk", "Telegrafia KF i FSK", "Dekoder transmisji GW FSK 100 Bd (shift 200/500/850 Hz).", HfModes, "fsk", 7_000_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 29. DANE KF (16)
        // =====================================================================
        feat!("hfd_pactor2", "PACTOR-II", "hf_data", "Dane KF", "Analizator 2-tonowej transmisji DPSK PACTOR-II (100 Bd, 450 Hz, detekcja cykli ARQ).", HfModes, "hf_data", 14_105_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_pactor3", "PACTOR-III", "hf_data", "Dane KF", "Analizator 18-tonowego modemu OFDM PACTOR-III (SL1–SL6, 2.2 kHz).", HfModes, "hf_data", 14_105_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "spectrum"),
        feat!("hfd_pactor4", "PACTOR-IV", "hf_data", "Dane KF", "Analizator szerokopasmowego jednonosnego modemu PSK/QAM PACTOR-IV (1800 sps).", HfModes, "hf_data", 14_105_000, Usb, 200.0, 2_800.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_mil188", "MIL-STD-188-110 serial", "hf_data", "Dane KF", "Analizator i detektor preambuły modemu szeregowego MIL-STD-188-110A/B (2400 sps 8-PSK, 75–9600 bps).", HfModes, "hf_data", 8_992_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_stanag4285", "STANAG 4285", "hf_data", "Dane KF", "Analizator i detektor synchronizacji 80-symbolowej NATO STANAG 4285 (2400 sps 8-PSK, 75–2400 bps).", HfModes, "hf_data", 6_500_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_stanag4539", "STANAG 4539", "hf_data", "Dane KF", "Analizator szybkiego modemu NATO STANAG 4539 (2400 sps 8-PSK/16/32/64-QAM, 3200–9600 bps).", HfModes, "hf_data", 6_500_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_3gale", "3G-ALE", "hf_data", "Dane KF", "Detektor i analizator wywołań automatycznych 3G-ALE (STANAG 4538 / MIL-STD-188-141B, 2400 sps PSK).", HfModes, "hf_data", 10_145_000, Usb, 200.0, 3_000.0, 2_048_000, None, true, "constellation"),
        feat!("hfd_link11", "Link 11 CLEW", "hf_data", "Dane KF", "Analizator taktycznego łącza morskiego NATO Link-11 CLEW (16-tonowy DQPSK 75 Bd, ton Dopplera 605 Hz).", HfModes, "hf_data", 5_500_000, Usb, 200.0, 3_200.0, 2_048_000, None, true, "spectrum"),
        feat!("hfd_arqe", "ARQ-E", "hf_data", "Dane KF", "Dekoder synchronicznego dalekopisu ARQ-E / ARQ-E3 (100/200 Bd FSK).", HfModes, "fsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_arqn", "ARQ-N", "hf_data", "Dane KF", "Dekoder systemu transmisji danych KF ARQ-N (96/100 Bd FSK).", HfModes, "fsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_autospec", "AUTOSPEC", "hf_data", "Dane KF", "Dekoder jednokierunkowej transmisji korekcyjnej FEC AUTOSPEC (68.5 / 100 Bd FSK).", HfModes, "fsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_spread", "SPREAD", "hf_data", "Dane KF", "Dekoder 11/21/51-kanałowego systemu KF SPREAD (FSK FEC).", HfModes, "fsk", 7_500_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_gtor", "G-TOR", "hf_data", "Dane KF", "Dekoder amatorskiego protokołu G-TOR (Golay Teleprinting Over Radio, 100/200/300 Bd FSK).", HfModes, "fsk", 14_085_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_rpr", "Robust Packet (RPR, needs a user test)", "hf_data", "Dane KF", "Analizator 8-tonowego modemu KF SCS Robust Packet Radio (300/600 bps OFDM-PSK, 10.1473 MHz).", HfModes, "hf_data", 10_147_300, Usb, 200.0, 2_500.0, 2_048_000, None, true, "spectrum"),
        feat!("hfd_ale2g", "HF ALE", "hf_data", "Dane KF", "Dekoder 2G-ALE (MIL-STD-188-141A — 8-FSK 125 Bd, tony 750–2500 Hz, adresy TO/TIS/TWAS).", HfModes, "ale2g", 14_109_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("hfd_pactor1", "PACTOR-I (experimental)", "hf_data", "Dane KF", "Dekoder eksperymentalny PACTOR-I (100/200 Bd FSK shift 200 Hz, ramki ARQ/FEC).", HfModes, "fsk", 14_090_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),

        // =====================================================================
        // 30. SAT. POGODOWE - NISKA SZYBK. (13)
        // =====================================================================
        feat!("sl_meteor_lrpt", "Meteor-M LRPT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Odbiornik i dekoder Meteor-M2-3 / M2-4 LRPT (137.900 MHz, FM/OQPSK ±65 kHz, 72 ksps CADU + obrazy Ziemi).", WidebandIot, "sat_low", 137_900_000, Meteor, -65_000.0, 65_000.0, 2_048_000, Some("satdump"), true, "image"),
        feat!("sl_goes_hrit", "GOES HRIT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "GOES-16/18/19 HRIT/EMWIN L-Band (1694.1 MHz, 927 ksps BPSK).", WidebandIot, "sat_low", 1_694_100_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_elektro_l", "Elektro-L", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Elektro-L N2/N3/N4 HRIT/LRIT L-Band (1691.0 MHz, BPSK).", WidebandIot, "sat_low", 1_691_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_gk2a_lrit", "GK-2A LRIT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "GEO-KOMPSAT-2A LRIT L-Band (1692.14 MHz, 64 kbps BPSK).", WidebandIot, "sat_low", 1_692_140_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_gk2a_hrit", "GK-2A HRIT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "GEO-KOMPSAT-2A HRIT L-Band (1695.4 MHz).", WidebandIot, "sat_low", 1_695_400_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_fy4_lrit", "FY-4 LRIT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "FengYun-4A/B LRIT L-Band (1681.0 MHz).", WidebandIot, "sat_low", 1_681_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_fy4a_hrit", "FY-4A HRIT-II/III", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "FengYun-4A HRIT-II/III L-Band (1687.0 MHz).", WidebandIot, "sat_low", 1_687_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_fy2_svissr", "FY-2 S-VISSR", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "FengYun-2G/H Stretched-VISSR L-Band (1687.5 MHz, 660 kbps BPSK).", WidebandIot, "sat_low", 1_687_500_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_noaa_apt", "NOAA APT", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Wbudowany dekoder obrazów Ziemi NOAA 15/18/19 APT na żywo (137.1 / 137.62 / 137.9125 MHz, FM ±20 kHz, podnośna 2400 Hz)!", WidebandIot, "noaa_apt", 137_620_000, NoaaApt, -20_000.0, 20_000.0, 2_048_000, Some("satdump"), true, "image"),
        feat!("sl_noaa_dsb", "NOAA DSB", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "NOAA Direct Sounder Broadcast (137.350 / 137.770 MHz, 8320 bps split-phase PM — TIP telemetria).", WidebandIot, "sat_low", 137_350_000, Fm, -15_000.0, 15_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_elektro_rdas", "Elektro-L RDAS", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Elektro-L L-Band RDAS (1693.0 MHz).", WidebandIot, "sat_low", 1_693_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_arktika_rdas", "Arktika-M RDAS", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Arktika-M N1/N2 orbita Molniya L-Band RDAS (1693.0 MHz).", WidebandIot, "sat_low", 1_693_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),
        feat!("sl_arktika_ggak", "Arktika-M GGAK", "sat_wx_low", "Sat. Pogodowe - Niska Szybk.", "Arktika-M telemetria geofizyczna GGAK-E L-Band (1691.0 MHz).", WidebandIot, "sat_low", 1_691_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("satdump"), true, "constellation"),

        // =====================================================================
        // 31. KOMÓRKOWA I KOLEJ (12)
        // =====================================================================
        feat!("cr_eot_hot", "End of train (AAR EOT/HOT)", "cell_rail", "Komórkowa i Kolej", "Dekoder telemetrii końca pociągu AAR EOT/HOT (457.9375 / 452.9375 MHz, 1200 bps FFSK — ciśnienie hamulców, ID).", CommsPaging, "rail", 457_937_500, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("cr_cell_towers", "Cell towers", "cell_rail", "Komórkowa i Kolej", "Skaner stacji bazowych GSM / LTE (wykrywa kanały BCCH/PSS, moc RSRP i offset PPM do kalibracji SDR).", CommsPaging, "cellular", 942_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_5g_nr", "5G NR cells", "cell_rail", "Komórkowa i Kolej", "Analizator bloków SSB i nośnych komórkowych 5G NR (n28 700 / n1 2100 / n78 3500 MHz).", CommsPaging, "cellular", 773_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_nbiot", "NB-IoT cells", "cell_rail", "Komórkowa i Kolej", "Detektor wąskopasmowych komórek 180 kHz Narrowband IoT (B20 800 MHz / B8 900 MHz).", CommsPaging, "cellular", 806_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_gsmr", "GSM-R", "cell_rail", "Komórkowa i Kolej", "Monitor kolejowej sieci komórkowej GSM-R (921–925 MHz Downlink: ARFCN 955–973, moc i nośne BCCH).", CommsPaging, "cellular", 923_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_klw", "KLW", "cell_rail", "Komórkowa i Kolej", "Dekoder kolejowej telemetrii KLW (457.950 MHz 1200 bps FFSK — ciśnienie i stan końcowy składu).", CommsPaging, "rail", 457_950_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("cr_tdcs", "TDCS", "cell_rail", "Komórkowa i Kolej", "Analizator kolejowego systemu dyspozytorskiego TDCS / CTCS (457–467 MHz FSK).", CommsPaging, "rail", 457_700_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("cr_lbj", "LBJ", "cell_rail", "Komórkowa i Kolej", "Dekoder kolejowych komunikatów ostrzegawczych LBJ (821.2375 MHz POCSAG 1200 — numer pociągu, prędkość, km).", CommsPaging, "paging", 821_237_500, Pocsag, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("cr_umts", "UMTS cells", "cell_rail", "Komórkowa i Kolej", "Analizator nośnych 5 MHz W-CDMA / UMTS (900 / 2100 MHz).", CommsPaging, "cellular", 930_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_cdma2000", "CDMA2000 cells", "cell_rail", "Komórkowa i Kolej", "Analizator nośnych 1.25 MHz CDMA2000 (450 / 850 MHz).", CommsPaging, "cellular", 465_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_tdscdma", "TD-SCDMA cells", "cell_rail", "Komórkowa i Kolej", "Analizator nośnych 1.6 MHz TDD TD-SCDMA.", CommsPaging, "cellular", 2_015_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("cr_eurobalise", "EBICab / Eurobalise (needs a user test)", "cell_rail", "Komórkowa i Kolej", "Detektor wzbudzenia 27.095 MHz oraz telegramów 4.234 MHz FSK balis kolejowych ETCS Eurobalise / EBICab.", CommsPaging, "rail", 27_095_000, Fm, -22_000.0, 22_000.0, 2_048_000, None, true, "pulses"),

        // =====================================================================
        // 32. PAGERY (6)
        // =====================================================================
        feat!("pg_ermes", "ERMES paging", "pagers", "Pagery", "Dekoder europejskiego standardu przywoławczego ERMES (169.425–169.800 MHz, 4-PAM 6250 bps).", CommsPaging, "paging", 169_650_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),
        feat!("pg_mobitex", "MOBITEX", "pagers", "Pagery", "Dekoder sieci pakietowej i przywoławczej MOBITEX (8000 bps GMSK, ramki MPAK).", CommsPaging, "paging", 435_950_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, false, "frames"),
        feat!("pg_pocsag", "POCSAG", "pagers", "Pagery", "Wbudowany dekoder pagerów POCSAG 512 / 1200 / 2400 Bd (RIC, funkcja, tekst alfanumeryczny/numeryczny).", CommsPaging, "paging", 173_225_000, Pocsag, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("pg_stqc", "STQC / DSP-50 (OSP/PSP)", "pagers", "Pagery", "Wbudowany dekoder polskiego systemu selektywnego alarmowania STQC / DSP-50 (OSP/PSP, tony 980/1197/1446/1795/2105 Hz, kod czwórkowy, 3-ton oraz 7+8-ton).", NavRadar, "tones", 148_912_500, Stqc, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("pg_flex", "FLEX", "pagers", "Pagery", "Dekoder szybkich pagerów Motorola FLEX (1600/3200/6400 bps 2-FSK/4-FSK, synchronizacja fazowa).", CommsPaging, "flex", 169_650_000, Fm, -12_500.0, 12_500.0, 2_048_000, Some("multimon_ng"), false, "frames"),
        feat!("pg_golay", "Golay paging (GSC)", "pagers", "Pagery", "Dekoder systemu Golay Sequential Code (GSC 300/600 bps FSK, kod korekcyjny Golaya 23,12).", CommsPaging, "paging", 152_480_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("pg_multitone", "Multitone Paging", "pagers", "Pagery", "Dekoder szpitalnych i zakładowych pagerów wielotonowych (CCIR / ZVEI / EEA / 5-Tone).", NavRadar, "tones", 153_000_000, Fm, -6_250.0, 6_250.0, 2_048_000, Some("multimon_ng"), false, "frames"),

        // =====================================================================
        // 33. TV (20)
        // =====================================================================
        feat!("tv_dvb", "DVB", "tv", "TV", "Analizator multipleksów naziemnej telewizji cyfrowej DVB-T / DVB-T2 (470–694 MHz, OFDM piloci i moc kanału).", WidebandIot, "tv_digital", 530_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "spectrum"),
        feat!("tv_auto", "TV (auto)", "tv", "TV", "Automatyczny detektor standardu telewizyjnego (rozpoznaje DVB-T/T2, ATSC, ISDB-T oraz analogowe PAL/NTSC).", WidebandIot, "tv_digital", 530_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "spectrum"),
        feat!("tv_atsc", "ATSC", "tv", "TV", "Analizator amerykańskiej telewizji cyfrowej ATSC 1.0 (8-VSB, pilot +309 kHz od dolnej krawędzi).", WidebandIot, "tv_digital", 533_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "spectrum"),
        feat!("tv_atsc3", "ATSC 3.0", "tv", "TV", "Analizator telewizji nowej generacji ATSC 3.0 (bootstrap OFDM 4.5 MHz).", WidebandIot, "tv_digital", 533_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "spectrum"),
        feat!("tv_isdbt", "ISDB-T", "tv", "TV", "Analizator telewizji ISDB-T (13 segmentów BST-OFDM, 6 MHz).", WidebandIot, "tv_digital", 533_142_857, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tv_isdbtsb", "ISDB-TSB", "tv", "TV", "Analizator 1-segmentowej radiofonii/TV ISDB-TSB (429 kHz OFDM).", WidebandIot, "tv_digital", 190_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tv_dvbs2", "DVB-S/S2", "tv", "TV", "Analizator transponderów satelitarnych DVB-S/S2 (L-Band LNB IF 950–2150 MHz, QPSK/8PSK).", WidebandIot, "tv_digital", 1_197_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "constellation"),
        feat!("tv_dvbnip", "DVB-NIP", "tv", "TV", "Analizator transmisji Native IP Over Broadcast DVB-NIP (DVB-S2X / DVB-T2).", WidebandIot, "tv_digital", 1_200_000_000, Data, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "spectrum"),
        feat!("tv_iptv", "Internet TV (IPTV)", "tv", "TV", "Wbudowany odtwarzacz Internet TV (HLS / M3U / MPEG-TS) z automatycznym wyszukiwaniem publicznych kanałów (Polska, Wiadomości, Nauka, Pogoda, Dokumentalne, Muzyka) + proxy anty-CORS (nie używa RTL-SDR).", WidebandIot, "iptv", 0, Data, 0.0, 0.0, 2_048_000, None, false, "iptv"),
        feat!("tv_sat_beacon", "TV sat beacon decoder", "tv", "TV", "Detektor i pomiar mocy beaconów telemetrii satelitów TV (HotBird / Astra — LNB IF 10700–12750 MHz).", Meter, "carrier_acc", 1_950_000_000, Cw, -2_000.0, 2_000.0, 2_048_000, None, true, "gauge"),
        feat!("tv_dtmb", "DTMB", "tv", "TV", "Analizator standardu telewizji cyfrowej DTMB (TDS-OFDM 8 MHz).", WidebandIot, "tv_digital", 530_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tv_isdbs", "ISDB-S (BS)", "tv", "TV", "Analizator satelitarnego standardu ISDB-S (8PSK/QPSK LNB IF).", WidebandIot, "tv_digital", 1_318_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),
        feat!("tv_dvbsh", "DVB-SH", "tv", "TV", "Analizator satelitarno-naziemnej telewizji mobilnej S-Band DVB-SH (2170–2200 MHz).", WidebandIot, "tv_digital", 2_185_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tv_dvbc2", "DVB-C2", "tv", "TV", "Analizator kablowej telewizji cyfrowej OFDM DVB-C2 (110–862 MHz).", WidebandIot, "tv_digital", 450_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),
        feat!("tv_dvbc", "DVB-C", "tv", "TV", "Analizator telewizji kablowej DVB-C (64/256-QAM, pomiar MER i symbol rate).", WidebandIot, "tv_digital", 450_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "constellation"),
        feat!("tv_analog", "Analog TV", "tv", "TV", "Wbudowany odbiornik telewizji analogowej PAL/NTSC/SECAM — dekodowanie impulsów H/V-Sync i podgląd obrazu B&W na żywo!", WidebandIot, "analog_tv", 495_250_000, Am, -22_000.0, 22_000.0, 2_048_000, Some("ffmpeg"), true, "image"),
        feat!("tv_fpv_analog", "FPV video (analog)", "tv", "TV", "Odbiornik analogowego wideo z dronów FPV (5.8 GHz / 1.2 GHz FM-Video PAL/NTSC) z podglądem klatek na żywo!", WidebandIot, "fpv", 5_800_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, Some("ffmpeg"), true, "image"),
        feat!("tv_mac", "MAC", "tv", "TV", "Analizator historycznego standardu telewizji satelitarnej D2-MAC / B-MAC (LNB IF).", WidebandIot, "analog_tv", 1_200_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "image"),
        feat!("tv_muse", "MUSE", "tv", "TV", "Analizator japońskiego analogowego HDTV MUSE Hi-Vision (1125 linii).", WidebandIot, "analog_tv", 1_200_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, true, "image"),
        feat!("tv_cmmb", "CMMB", "tv", "TV", "Analizator mobilnej telewizji OFDM CMMB (UHF / S-Band).", WidebandIot, "tv_digital", 700_000_000, Data, -22_000.0, 22_000.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 34. WTYCZKI (1)
        // =====================================================================
        feat!("ext_plugins", "Plugins", "plugins", "Wtyczki", "Menedżer wtyczek i zewnętrznych koderów/dekoderów Plug & Play (instalacja 1 kliknięciem, potoki IQ/audio).", CustomBuilder, "plugins", 100_000_000, Wfm, -110_000.0, 110_000.0, 2_048_000, None, false, "metrics"),

        // =====================================================================
        // 35. KRIS CUSTOM MODES (6)
        // =====================================================================
        feat!("kris_kaal", "KAAL", "kris_modes", "Kris custom modes", "Tryb specjalny KAAL (konfigurowalny profil FSK/OOK/Audio z pełną regulacją parametrów i rejestracją ramek).", CustomBuilder, "kaal", 433_920_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("kris_kavb", "KAVB", "kris_modes", "Kris custom modes", "Tryb specjalny KAVB (profil analizy pasma głosowego i sygnalizacji z pełną konfiguracją).", CustomBuilder, "kavb", 145_500_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("kris_kait", "KAIT", "kris_modes", "Kris custom modes", "Tryb specjalny KAIT (profil telemetrii impulsowej i interwałowej).", CustomBuilder, "kait", 433_920_000, Am, -12_500.0, 12_500.0, 2_048_000, None, true, "pulses"),
        feat!("kris_kapp", "KAPP", "kris_modes", "Kris custom modes", "Tryb specjalny KAPP (profil pakietowy z konfigurowalnym słowem synchronizacji i CRC).", CustomBuilder, "kapp", 144_800_000, Fm, -6_250.0, 6_250.0, 2_048_000, None, false, "frames"),
        feat!("kris_kaft", "KAFT", "kris_modes", "Kris custom modes", "Tryb specjalny KAFT (profil wielotonowy FSK/MFSK z korelacją czasową NTP).", CustomBuilder, "kaft", 14_074_000, Usb, 200.0, 2_800.0, 2_048_000, None, false, "frames"),
        feat!("kris_kaws", "KAWS", "kris_modes", "Kris custom modes", "Tryb specjalny KAWS (profil słabosygnałowy i pomiarowy z uśrednianiem widma).", CustomBuilder, "kaws", 14_095_600, Usb, 200.0, 2_800.0, 2_048_000, None, true, "spectrum"),

        // =====================================================================
        // 36. CUSTOM MODES (1)
        // =====================================================================
        feat!("custom_builder", "Mode Builder", "custom_modes", "Custom Modes", "Kreator własnych trybów i dekoderów SDR (wybór modulacji OOK/FSK/PSK/AFSK/MFSK/LoRa, baud, shift, sync HEX, CRC + zapis).", CustomBuilder, "builder", 433_920_000, Fm, -12_500.0, 12_500.0, 2_048_000, None, true, "frames"),
    ]
}

pub fn list_categories(features: &[AdvFeatureSpec]) -> Vec<AdvCategoryInfo> {
    let icon_for = |id: &str| -> &'static str {
        match id {
            "rc_drones" | "drones_ga" => "i-radio",
            "wireless" | "mesh_lora" => "i-globe",
            "vehicles" | "cell_rail" => "i-activity",
            "air_nav" | "aviation_data" | "radars" => "i-compass",
            "radio_comms" | "ham_voice" => "i-mic",
            "weather_probes" | "sat_wx_high" | "sat_wx_low" => "i-cloud",
            "science" | "cubesats" | "sat_mobile" => "i-sparkles",
            "broadcast" | "tv" => "i-tv",
            "meters" | "receivers" => "i-sliders",
            "rfi" => "i-zap",
            "smart_rfid" | "pagers" => "i-cpu",
            "sar" => "i-shield",
            "ham_text" | "ham_weak" | "ham_img" | "hf_monitoring" | "hf_fsk" | "hf_data" => "i-terminal",
            "maritime" | "navigation" => "i-map",
            "plugins" | "kris_modes" | "custom_modes" => "i-wrench",
            _ => "i-radio",
        }
    };

    let mut out: Vec<AdvCategoryInfo> = Vec::new();
    for f in features {
        if let Some(existing) = out.iter_mut().find(|c| c.id == f.category_id) {
            existing.count += 1;
        } else {
            out.push(AdvCategoryInfo {
                id: f.category_id,
                name: f.category_name,
                icon: icon_for(f.category_id),
                count: 1,
            });
        }
    }
    out
}

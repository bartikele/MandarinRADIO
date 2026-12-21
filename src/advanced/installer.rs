//! Plug & Play Codec / External Decoder Auto-Detection & Installer Manager.
//!
//! Every advanced feature in RadioServer has a native pure-Rust DSP engine built in AND
//! optional companion open-source codecs/decoders (apt packages / CLI tools) that can be
//! installed automatically on Linux/Raspberry Pi via `mandarinsdr-ctl install-decoders`
//! or detected in `./decoders/` and `$PATH` on Windows/Linux.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecPackageSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub binary: &'static str,
    pub apt_package: Option<&'static str>,
    pub categories: &'static str,
    pub description: &'static str,
    pub native_builtin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecStatus {
    pub id: String,
    pub name: String,
    pub binary: String,
    pub apt_package: Option<String>,
    pub categories: String,
    pub description: String,
    pub native_builtin: bool,
    pub installed: bool,
    pub resolved_path: Option<String>,
    pub installing: bool,
    pub last_message: Option<String>,
}

pub fn all_codec_packages() -> &'static [CodecPackageSpec] {
    &[
        CodecPackageSpec {
            id: "native_rust_dsp",
            name: "MandarinSDR Native Rust DSP Suite",
            binary: "builtin",
            apt_package: None,
            categories: "Wszystkie 33 kategorie (Mierniki, RFI, OOK/433, LoRa, DMR/P25/NXDN/YSF/M17/D-STAR, FT8/FT4, SSTV, APT, AIS, VOR/ILS, Radar, TV, KF)",
            description: "Wbudowany silnik DSP w czystym Rust — działa natychmiast bez instalacji (Plug & Play).",
            native_builtin: true,
        },
        CodecPackageSpec {
            id: "rtl_433",
            name: "rtl_433 (Czujniki ISM / Sub-GHz / TPMS)",
            binary: "rtl_433",
            apt_package: Some("rtl-433"),
            categories: "Urządzenia Smart i RFID, Pogoda i Sondy",
            description: "Rozszerzona baza ponad 250 protokołów czujników 433/868/915 MHz, TPMS i liczników Wireless M-Bus.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "multimon_ng",
            name: "multimon-ng (Pagery POCSAG/FLEX/DTMF/AFSK/ZVEI)",
            binary: "multimon-ng",
            apt_package: Some("multimon-ng"),
            categories: "Pagery, Łączność radiowa, Nawigacja",
            description: "Dodatkowy koder/dekoder POCSAG, FLEX, EAS/SAME, DTMF, ZVEI, CCIR, AFSK1200 i MORSE.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "codec2",
            name: "Codec2 / FreeDV (freedv_rx)",
            binary: "freedv_rx",
            apt_package: Some("codec2"),
            categories: "Krótkofalarstwo - Mowa i Pakiety",
            description: "Kodek mowy cyfrowej FreeDV 700D / 700E / 1600 / 2020 dla pasm KF.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "dsd_fme",
            name: "DSD-FME (DMR / P25 P2 / NXDN / dPMR / EDACS / ProVoice)",
            binary: "dsd-fme",
            apt_package: None,
            categories: "Łączność radiowa",
            description: "Opcjonalny zaawansowany dekoder trunkingu P25 Phase 2, dPMR, EDACS i cyfrowej mowy.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "direwolf",
            name: "Dire Wolf (APRS / HF Packet 300 Bd / FX.25 / IL2P)",
            binary: "direwolf",
            apt_package: Some("direwolf"),
            categories: "Krótkofalarstwo - Mowa i Pakiety, CubeSaty",
            description: "Modem pakietowy AX.25 300/1200/9600 Bd, FX.25 i IL2P.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "wsjtx",
            name: "WSJT-X (FT8 / FT4 / JT65 / JT9 / Q65 / FST4 / MSK144 / WSPR)",
            binary: "jt9",
            apt_package: Some("wsjtx"),
            categories: "Krótkofalarstwo - Słabe sygnały",
            description: "Oficjalny zestaw dekoderów słabych sygnałów WSJT-X dla emisji EME/HF/VHF.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "fldigi",
            name: "FLDigi (Olivia / Contestia / MT63 / THOR / DominoEX / MFSK / WEFAX)",
            binary: "fldigi",
            apt_package: Some("fldigi"),
            categories: "Krótkofalarstwo - Tekst, Żegluga",
            description: "Rozszerzony zestaw modemów tekstowych KF i faksymile pogodowego.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "satdump",
            name: "SatDump (HRPT / LRPT / GOES / GK-2A / Elektro-L / MetOp / JPSS)",
            binary: "satdump",
            apt_package: None,
            categories: "Sat. pogodowe (niska i wysoka szybk.), CubeSaty, Satelity mobilne",
            description: "Kompletny silnik dekodowania obrazów satelitarnych LEO/GEO, CCSDS, xRIT i telemetrycznych.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "ais_catcher",
            name: "AIS-catcher (AIS / VDES)",
            binary: "AIS-catcher",
            apt_package: None,
            categories: "Żegluga",
            description: "Wielokanałowy dekoder statków AIS i VDES.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "acarsdec",
            name: "acarsdec (ACARS VHF)",
            binary: "acarsdec",
            apt_package: None,
            categories: "Dane lotnicze",
            description: "Wielokanałowy dekoder depesz lotniczych ACARS.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "dumpvdl2",
            name: "dumpvdl2 (VDL Mode 2)",
            binary: "dumpvdl2",
            apt_package: None,
            categories: "Dane lotnicze",
            description: "Dekoder lotniczego łącza danych VDL2 (31.5 kbps D8PSK).",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "dump1090",
            name: "dump1090 / readsb (ADS-B / Mode A/C / Mode S)",
            binary: "dump1090",
            apt_package: Some("dump1090-mutability"),
            categories: "Dane lotnicze, Radary",
            description: "Opcjonalny dekoder transponderów lotniczych 1090 MHz (obok wbudowanego Rust ADS-B).",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "welle_cli",
            name: "welle-cli (DAB / DAB+)",
            binary: "welle-cli",
            apt_package: Some("welle.io"),
            categories: "Radiofonia",
            description: "Dodatkowy dekoder DAB/DAB+ obok wbudowanego odbiornika Rust DAB+.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "nrsc5",
            name: "nrsc5 (HD Radio / IBOC)",
            binary: "nrsc5",
            apt_package: None,
            categories: "Radiofonia",
            description: "Dekoder amerykańskiego radia cyfrowego HD Radio (FM/AM IBOC).",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "dream",
            name: "Dream (DRM / HamDRM)",
            binary: "dream",
            apt_package: None,
            categories: "Radiofonia, Krótkofalarstwo - Obraz i Dane",
            description: "Dekoder Digital Radio Mondiale (DRM30 / DRM+ / HamDRM).",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "ffmpeg",
            name: "FFmpeg (DVB / IPTV / Analog TV / Audio)",
            binary: "ffmpeg",
            apt_package: Some("ffmpeg"),
            categories: "TV, Radiofonia",
            description: "Strumieniowanie i transkodowanie IPTV, DVB-T/S/C i audio.",
            native_builtin: false,
        },
        CodecPackageSpec {
            id: "sox",
            name: "SoX (Przetwarzanie i konwersja strumieni DSP)",
            binary: "sox",
            apt_package: Some("sox"),
            categories: "Odbiorniki i Analizatory, Mierniki",
            description: "Narzędzia resamplingu i przetwarzania potoków audio dla zewnętrznych koderów.",
            native_builtin: false,
        },
    ]
}

fn find_binary_on_system(bin: &str) -> Option<String> {
    if bin == "builtin" {
        return Some("wbudowany (Rust DSP)".to_string());
    }
    let candidates = if cfg!(windows) {
        vec![format!("{}.exe", bin), bin.to_string()]
    } else {
        vec![bin.to_string()]
    };

    // 1. Check local ./decoders/ directory next to executable or CWD
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from("decoders")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("decoders"));
        }
    }
    for dir in dirs {
        for cand in &candidates {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p.display().to_string());
            }
        }
    }

    // 2. Check PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for cand in &candidates {
                let p = dir.join(cand);
                if p.is_file() {
                    return Some(p.display().to_string());
                }
            }
        }
    }
    None
}

#[derive(Clone, Default)]
pub struct CodecInstallerManager {
    states: Arc<RwLock<HashMap<String, (bool, Option<String>)>>>,
}

impl CodecInstallerManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list_status(&self) -> Vec<CodecStatus> {
        let st = self.states.read();
        all_codec_packages()
            .iter()
            .map(|spec| {
                let resolved = find_binary_on_system(spec.binary);
                let (installing, last_msg) = st
                    .get(spec.id)
                    .cloned()
                    .unwrap_or((false, None));
                CodecStatus {
                    id: spec.id.to_string(),
                    name: spec.name.to_string(),
                    binary: spec.binary.to_string(),
                    apt_package: spec.apt_package.map(|s| s.to_string()),
                    categories: spec.categories.to_string(),
                    description: spec.description.to_string(),
                    native_builtin: spec.native_builtin,
                    installed: spec.native_builtin || resolved.is_some(),
                    resolved_path: resolved,
                    installing,
                    last_message: last_msg,
                }
            })
            .collect()
    }

    /// Trigger plug-and-play installation for a specific codec id (or `"all"` for all apt-available codecs).
    pub async fn install_codec(&self, codec_id: &str) -> Result<String, String> {
        let targets: Vec<&CodecPackageSpec> = if codec_id == "all" {
            all_codec_packages()
                .iter()
                .filter(|c| !c.native_builtin && c.apt_package.is_some())
                .collect()
        } else {
            let spec = all_codec_packages()
                .iter()
                .find(|c| c.id == codec_id)
                .ok_or_else(|| format!("Nieznany koder: {}", codec_id))?;
            if spec.native_builtin {
                return Ok("Silnik Rust DSP jest już wbudowany i gotowy do pracy.".to_string());
            }
            if find_binary_on_system(spec.binary).is_some() {
                return Ok(format!("Koder '{}' jest już zainstalowany.", spec.name));
            }
            vec![spec]
        };

        let apt_pkgs: Vec<&str> = targets
            .iter()
            .filter_map(|c| c.apt_package)
            .collect();

        if apt_pkgs.is_empty() {
            return Ok(
                "Ten koder korzysta z wbudowanego silnika Rust DSP (Plug & Play) — opcjonalna wersja zewnętrzna wymaga kompilacji ze źródeł do katalogu ./decoders/.".to_string()
            );
        }

        if cfg!(windows) {
            return Ok(format!(
                "Wbudowany silnik Rust DSP dla wybranej funkcji działa już w trybie Plug & Play na Windows. Opcjonalne pakiety CLI ({}) można opcjonalnie umieścić w katalogu ./decoders/.",
                apt_pkgs.join(", ")
            ));
        }

        {
            let mut st = self.states.write();
            for t in &targets {
                st.insert(
                    t.id.to_string(),
                    (true, Some("Instalowanie pakietu koderów (APT)...".to_string())),
                );
            }
        }

        // On Linux / Raspberry Pi use scoped `sudo -n /usr/bin/mandarinsdr-ctl install-decoders <pkgs...>`
        let mut cmd = Command::new("sudo");
        cmd.arg("-n")
            .arg("/usr/bin/mandarinsdr-ctl")
            .arg("install-decoders");
        for p in &apt_pkgs {
            cmd.arg(p);
        }

        let res = cmd.output().await;
        let msg = match res {
            Ok(out) if out.status.success() => {
                format!(
                    "Zainstalowano kodery ({}): gotowe w trybie Plug & Play!",
                    apt_pkgs.join(", ")
                )
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                format!(
                    "Instalacja APT zwróciła kod {:?}: {} {} (wbudowany silnik Rust DSP nadal działa natywnie).",
                    out.status.code(),
                    stderr.trim(),
                    stdout.trim()
                )
            }
            Err(e) => {
                format!(
                    "Nie udało się uruchomić instalatora systemowego ({}) — uruchom ręcznie: sudo mandarinsdr-ctl install-decoders {} (silnik Rust DSP działa natywnie).",
                    e,
                    apt_pkgs.join(" ")
                )
            }
        };

        {
            let mut st = self.states.write();
            for t in &targets {
                st.insert(t.id.to_string(), (false, Some(msg.clone())));
            }
        }

        Ok(msg)
    }
}

//! Embedded Native Windows WinUSB Driver Inspector & Installer (powered by `libwdi` / `wdi-rs`).
//!
//! Zero external downloads, zero Zadig GUI clicking:
//! - Inspects connected RTL-SDR V3/V4 USB interfaces directly via `libwdi` (`create_list`).
//! - Installs/replaces the Interface 0 driver with signed Microsoft **WinUSB** in-process
//!   via `wdi_rs::prepare_driver` + `wdi_rs::install_driver`.
//! - Automatically requests standard Windows UAC elevation by re-invoking `rustsdr.exe --install-driver`
//!   if the main server is running without Administrator privileges.
//!
//! On Linux / Raspberry Pi 4, compiles without `wdi-rs` and reports usbfs/udev status.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct WinPnpDevice {
    pub friendly_name: String,
    pub instance_id: String,
    pub status: String,
    pub service: String,
    pub is_winusb: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WinDriverStatus {
    pub platform: String,
    pub supported: bool,
    pub winusb_ready: bool,
    pub dongle_connected: bool,
    pub summary: String,
    pub devices: Vec<WinPnpDevice>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WinDriverInstallResult {
    pub success: bool,
    pub message: String,
    pub logs: Vec<String>,
    pub status_after: WinDriverStatus,
}

#[cfg(windows)]
const KNOWN_RTL_IDS: &[(u16, u16)] = &[
    (0x0bda, 0x2838), // RTL-SDR Blog V3 / V4 / RTL2838UHIDIR
    (0x0bda, 0x2832), // Generic RTL2832U
    (0x0ccd, 0x00a9), // Terratec Cinergy
    (0x0ccd, 0x00d3), // Terratec RC
    (0x1f4d, 0xb803), // GTek T803
    (0x1d19, 0x1101), // Dexatek
];

#[cfg(windows)]
fn is_known_rtl(vid: u16, pid: u16) -> bool {
    KNOWN_RTL_IDS.iter().any(|&(v, p)| v == vid && p == pid)
}

#[cfg(windows)]
fn is_target_sdr_interface(dev: &wdi_rs::Device) -> bool {
    is_known_rtl(dev.vid, dev.pid) && (!dev.is_composite || dev.mi == 0)
}

#[cfg(windows)]
fn driver_is_winusb(driver: Option<&str>) -> bool {
    driver
        .map(|d| d.to_ascii_lowercase().contains("winusb"))
        .unwrap_or(false)
}

#[cfg(windows)]
pub fn is_process_elevated() -> bool {
    use std::process::Command;
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
        ])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("true"),
        Err(_) => false,
    }
}

#[cfg(windows)]
pub async fn inspect_driver_status() -> WinDriverStatus {
    tokio::task::spawn_blocking(inspect_driver_status_sync)
        .await
        .unwrap_or_else(|_| WinDriverStatus {
            platform: "windows".to_string(),
            supported: true,
            winusb_ready: false,
            dongle_connected: false,
            summary: "Błąd wewnętrzny podczas skanowania urządzeń USB.".to_string(),
            devices: vec![],
        })
}

#[cfg(windows)]
pub fn inspect_driver_status_sync() -> WinDriverStatus {
    let mut devices = Vec::new();
    let mut winusb_ready = false;

    let opts = wdi_rs::CreateListOptions {
        list_all: true,
        list_hubs: false,
        trim_whitespaces: true,
    };

    if let Ok(list) = wdi_rs::create_list(opts) {
        for dev in list.iter() {
            if is_known_rtl(dev.vid, dev.pid) {
                let drv_name = dev.driver.clone().unwrap_or_else(|| "(brak)".to_string());
                let is_wusb = driver_is_winusb(dev.driver.as_deref());
                let is_if0 = !dev.is_composite || dev.mi == 0;
                if is_if0 && is_wusb {
                    winusb_ready = true;
                }
                let mi_tag = if dev.is_composite {
                    format!(" [MI_{:02}]", dev.mi)
                } else {
                    String::new()
                };
                devices.push(WinPnpDevice {
                    friendly_name: format!(
                        "{}{}",
                        dev.desc.as_deref().unwrap_or("RTL-SDR USB"),
                        mi_tag
                    ),
                    instance_id: dev
                        .device_id
                        .clone()
                        .or_else(|| dev.hardware_id.clone())
                        .unwrap_or_else(|| format!("VID_{:04X}&PID_{:04X}", dev.vid, dev.pid)),
                    status: if is_if0 {
                        if is_wusb { "SDR Interface 0 OK".to_string() } else { "Wymaga WinUSB".to_string() }
                    } else {
                        "Interfejs pomocniczy (IR)".to_string()
                    },
                    service: drv_name,
                    is_winusb: is_wusb,
                });
            }
        }
    }

    let dongle_connected = !devices.is_empty();
    let summary = if !dongle_connected {
        "Nie wykryto podłączonego odbiornika RTL-SDR V3/V4 w USB. Podłącz dongle do portu USB.".to_string()
    } else if winusb_ready {
        "Sterownik WinUSB jest zainstalowany i aktywny na Interface 0! RTL-SDR V3/V4 jest gotowy do pracy.".to_string()
    } else {
        "Wykryto odbiornik RTL-SDR w USB, ale Interface 0 NIE ma sterownika WinUSB (Windows używa domyślnego sterownika). Instalator wbudowany (libwdi) zainstaluje WinUSB automatycznie.".to_string()
    };

    WinDriverStatus {
        platform: "windows".to_string(),
        supported: true,
        winusb_ready,
        dongle_connected,
        summary,
        devices,
    }
}

/// Performs actual in-process libwdi WinUSB installation (must run with Administrator privileges!).
#[cfg(windows)]
pub fn install_winusb_in_process_sync() -> (bool, String, Vec<String>) {
    let mut logs = Vec::new();
    logs.push("=== MandarinSDR Wbudowany Instalator WinUSB (libwdi) ===".to_string());

    let opts = wdi_rs::CreateListOptions {
        list_all: true,
        list_hubs: false,
        trim_whitespaces: true,
    };

    let list = match wdi_rs::create_list(opts) {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("Błąd listowania urządzeń USB przez libwdi: {}", e);
            logs.push(msg.clone());
            return (false, msg, logs);
        }
    };

    let targets: Vec<wdi_rs::Device> = list
        .iter()
        .filter(|d| is_target_sdr_interface(d))
        .collect();

    if targets.is_empty() {
        let msg = "Nie znaleziono podłączonego urządzenia RTL-SDR V3/V4 (Interface 0) w USB.".to_string();
        logs.push(msg.clone());
        return (false, msg, logs);
    }

    let pkg_dir = std::env::temp_dir().join("rustsdr_winusb_pkg");
    let _ = std::fs::create_dir_all(&pkg_dir);
    let pkg_dir_str = pkg_dir.to_string_lossy().to_string();

    let mut installed_any = false;
    let mut any_error = None;

    for dev in targets {
        let desc = dev.desc.as_deref().unwrap_or("RTL-SDR Blog V3/V4");
        let cur_drv = dev.driver.as_deref().unwrap_or("(brak)");
        logs.push(format!(
            "Znaleziono: {} (VID={:04X} PID={:04X} MI={} obecny sterownik={})",
            desc, dev.vid, dev.pid, dev.mi, cur_drv
        ));

        if driver_is_winusb(dev.driver.as_deref()) {
            logs.push(" -> WinUSB jest już zainstalowany na tym urządzeniu.".to_string());
            installed_any = true;
            continue;
        }

        let mut prep_opts = wdi_rs::PrepareDriverOptions::default();
        prep_opts.driver_type = wdi_rs::DriverType::WinUsb;
        prep_opts.vendor_name = Some("MandarinSDR (WinUSB)".to_string());

        let inf_name = "rtlsdr_winusb.inf";
        logs.push(format!(
            " -> Przygotowywanie podpisanego pakietu WinUSB ({})...",
            pkg_dir_str
        ));
        if let Err(e) = wdi_rs::prepare_driver(&dev, &pkg_dir_str, inf_name, &prep_opts) {
            let err_s = format!("Błąd wdi_prepare_driver: {}", e);
            logs.push(format!(" -> {}", err_s));
            any_error = Some(err_s);
            continue;
        }

        logs.push(" -> Instalowanie sterownika WinUSB w systemie Windows (może potrwać kilka sekund)...".to_string());
        let inst_opts = wdi_rs::InstallDriverOptions::default();
        match wdi_rs::install_driver(&dev, &pkg_dir_str, inf_name, &inst_opts) {
            Ok(()) => {
                logs.push(" -> SUKCES! Sterownik WinUSB został zainstalowany!".to_string());
                installed_any = true;
            }
            Err(e) => {
                let err_s = format!("Błąd wdi_install_driver: {}", e);
                logs.push(format!(" -> {}", err_s));
                any_error = Some(err_s);
            }
        }
    }

    if installed_any {
        (
            true,
            "Sterownik WinUSB został pomyślnie zainstalowany przez wbudowany libwdi!".to_string(),
            logs,
        )
    } else {
        (
            false,
            any_error.unwrap_or_else(|| "Nie udało się zainstalować sterownika WinUSB.".to_string()),
            logs,
        )
    }
}

/// Runs automatic WinUSB installation:
/// - If already running as Administrator: executes `libwdi` directly in-process.
/// - Otherwise: re-launches `rustsdr.exe --install-driver` with standard Windows UAC elevation
///   and waits for completion!
#[cfg(windows)]
pub async fn install_winusb_driver_auto() -> WinDriverInstallResult {
    use tokio::process::Command;

    if is_process_elevated() {
        let (ok, msg, logs) = tokio::task::spawn_blocking(install_winusb_in_process_sync)
            .await
            .unwrap_or_else(|e| (false, format!("Panic instalatora: {}", e), vec![]));
        let status_after = inspect_driver_status().await;
        return WinDriverInstallResult {
            success: ok || status_after.winusb_ready,
            message: msg,
            logs,
            status_after,
        };
    }

    let mut logs = Vec::new();
    let log_file = std::env::temp_dir().join("rustsdr_winusb_install.log");
    let _ = std::fs::remove_file(&log_file);

    let exe_path = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().replace("\\\\?\\", ""),
        Err(e) => {
            let status_after = inspect_driver_status().await;
            return WinDriverInstallResult {
                success: false,
                message: format!("Nie można ustalić ścieżki exe: {}", e),
                logs,
                status_after,
            };
        }
    };
    let log_str = log_file.to_string_lossy().replace("\\\\?\\", "");

    logs.push("Wymagane uprawnienia administratora — otwieram okno UAC dla wbudowanego instalatora WinUSB (libwdi)...".to_string());

    let ps_cmd = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '--install-driver','--install-log','{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
        exe_path.replace('\'', "''"),
        log_str.replace('\'', "''"),
    );

    match Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_cmd])
        .output()
        .await
    {
        Ok(out) => {
            if !out.stderr.is_empty() {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if !err.is_empty() {
                    logs.push(err);
                }
            }
        }
        Err(e) => {
            logs.push(format!("Nie udało się uruchomić procesu UAC: {}", e));
        }
    }

    if let Ok(file_log) = std::fs::read_to_string(&log_file) {
        for line in file_log.lines() {
            let t = line.trim();
            if !t.is_empty() {
                logs.push(t.to_string());
            }
        }
    }

    // Small pause for Windows PnP to finalize WinUSB handle availability
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let status_after = inspect_driver_status().await;
    let success = status_after.winusb_ready;
    let message = if success {
        "Sterownik WinUSB został zainstalowany automatycznie! Odbiornik RTL-SDR V3/V4 jest gotowy.".to_string()
    } else if !status_after.dongle_connected {
        "Nie wykryto podłączonego odbiornika RTL-SDR w USB.".to_string()
    } else {
        "Instalacja WinUSB nie została ukończona (czy zatwierdzono okno UAC administratora?).".to_string()
    };

    WinDriverInstallResult {
        success,
        message,
        logs,
        status_after,
    }
}

#[cfg(not(windows))]
pub async fn inspect_driver_status() -> WinDriverStatus {
    let devs = crate::sdr::rtlsdr_usb::list_rtlsdr_devices();
    let connected = !devs.is_empty();
    WinDriverStatus {
        platform: std::env::consts::OS.to_string(),
        supported: false,
        winusb_ready: connected,
        dongle_connected: connected,
        summary: if connected {
            "Linux/Raspberry Pi: wykryto urządzenie RTL-SDR przez usbfs (nie wymaga WinUSB).".to_string()
        } else {
            "Linux/Raspberry Pi: podłącz odbiornik RTL-SDR USB. Pakiet mandarinsdr automatycznie instaluje reguły udev i blokuje dvb_usb_rtl28xxu.".to_string()
        },
        devices: vec![],
    }
}

#[cfg(not(windows))]
pub async fn install_winusb_driver_auto() -> WinDriverInstallResult {
    let status_after = inspect_driver_status().await;
    WinDriverInstallResult {
        success: false,
        message: "Automatyczny instalator WinUSB dotyczy tylko systemu Windows. Na Raspberry Pi 4 reguły udev są instalowane automatycznie przez pakiet .deb (mandarinsdr).".to_string(),
        logs: vec![],
        status_after,
    }
}

//! Native Pure-Rust RTL-SDR Blog V3 (R820T2) & RTL-SDR Blog V4 (R828D + HF Upconverter) USB Driver over `nusb`.
//!
//! Zero C dependencies (no libusb / librtlsdr DLL needed):
//! - Windows: works natively with WinUSB driver (automated installer included!)
//! - Raspberry Pi 4 / Linux: works natively via kernel usbfs + udev rules
//!
//! Supported hardware features:
//! - Auto-detection of R820T/R820T2 (I2C 0x34, RTL-SDR V3) vs R828D (I2C 0x74, RTL-SDR Blog V4)
//! - RTL-SDR Blog V4: 28.8 MHz TCXO, built-in +28.8 MHz HF Upconverter (0.5 - 28.8 MHz),
//!   triplexer RF input path switching (CABLE2 HF / CABLE1 VHF / AIR UHF), built-in Notch filter
//! - RTL-SDR Blog V3: Direct Sampling Q-branch (0.5 - 24 MHz HF) + Auto-HF switching
//! - 4.5V Bias-Tee control via RTL2832U GPIO 0 (both V3 and V4)
//! - Pipelined multi-URB async bulk streaming (zero dropped blocks)

use anyhow::{anyhow, bail, Context, Result};
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient, RequestBuffer};
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::config::HardwareModel;
use crate::sdr::{
    DirectSamplingMode, HardwareCommand, HardwareState, IqBlock, RfBandPath, TunerChip,
    UsbDeviceEntry, R820T_GAINS_TENTHS_DB,
};

const DEF_RTL_XTAL_FREQ: u32 = 28_800_000;
const R828D_GENERIC_XTAL_FREQ: u32 = 16_000_000;
const V4_UPCONVERTER_OFFSET_HZ: u64 = 28_800_000;
const R82XX_IF_FREQ: u32 = 3_570_000;
const R820T_I2C_ADDR: u16 = 0x34;
const R828D_I2C_ADDR: u16 = 0x74;
const R82XX_CHECK_VAL: u8 = 0x69;

// RTL2832U USB/SYS/IIC blocks
const USBB: u16 = 1;
const SYSB: u16 = 2;
const IICB: u16 = 6;

// USB registers
const USB_SYSCTL: u16 = 0x2000;
const USB_EPA_CTL: u16 = 0x2148;
const USB_EPA_MAXPKT: u16 = 0x2158;

// SYS registers
const DEMOD_CTL: u16 = 0x3000;
const GPO: u16 = 0x3001;
const GPOE: u16 = 0x3003;
const GPD: u16 = 0x3004;
const DEMOD_CTL_1: u16 = 0x300b;

const KNOWN_DEVICES: &[(u16, u16, &str)] = &[
    (0x0bda, 0x2838, "RTL-SDR Blog V3/V4 (RTL2838UHIDIR)"),
    (0x0bda, 0x2832, "Generic RTL2832U OEM"),
    (0x0ccd, 0x00a9, "Terratec Cinergy T Stick Black"),
    (0x0ccd, 0x00d3, "Terratec Cinergy T Stick RC"),
    (0x1f4d, 0xb803, "GTek T803 RTL2832U"),
    (0x1d19, 0x1101, "Dexatek DK DVB-T Dongle"),
];

/// Standard Osmocom RTL2832U 16-tap FIR coefficients
const FIR_DEFAULT: [i16; 16] = [
    -54, -36, -41, -40, -32, -14, 14, 53,
    101, 156, 215, 273, 327, 372, 404, 421,
];

/// R820T / R820T2 / R828D initial registers 0x05..=0x1f
const R82XX_INIT_ARRAY: [u8; 27] = [
    0x83, 0x32, 0x75, // 05..07
    0xc0, 0x40, 0xd6, 0x6c, // 08..0b
    0xf5, 0x63, 0x75, 0x68, // 0c..0f
    0x6c, 0x83, 0x80, 0x00, // 10..13
    0x0f, 0x00, 0xc0, 0x30, // 14..17
    0x48, 0xcc, 0x60, 0x00, // 18..1b
    0x54, 0xae, 0x4a, 0xc0, // 1c..1f
];

fn infer_model_from_strings(mfg: &str, prod: &str) -> HardwareModel {
    let joined = format!("{} {}", mfg, prod).to_ascii_lowercase();
    if joined.contains("v4") || joined.contains("blog v4") {
        HardwareModel::BlogV4
    } else if joined.contains("v3") || joined.contains("blog v3") {
        HardwareModel::BlogV3
    } else {
        HardwareModel::Auto
    }
}

pub fn list_rtlsdr_devices() -> Vec<UsbDeviceEntry> {
    let mut found = Vec::new();
    if let Ok(devs) = nusb::list_devices() {
        for dev in devs {
            for &(vid, pid, desc) in KNOWN_DEVICES {
                if dev.vendor_id() == vid && dev.product_id() == pid {
                    let prod = dev
                        .product_string()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| desc.to_string());
                    let mfg = dev
                        .manufacturer_string()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "Realtek".to_string());
                    let serial = dev
                        .serial_number()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "00000001".to_string());
                    let detected_model = infer_model_from_strings(&mfg, &prod);
                    found.push(UsbDeviceEntry {
                        index: found.len(),
                        name: prod,
                        manufacturer: mfg,
                        serial,
                        vid,
                        pid,
                        detected_model,
                    });
                    break;
                }
            }
        }
    }
    found
}

pub struct RtlSdrUsb {
    iface: nusb::Interface,
    device_name: String,
    tuner_chip: TunerChip,
    tuner_i2c_addr: u16,
    is_blog_v4: bool,
    detected_model: HardwareModel,
    rtl_xtal_freq: u32,
    tuner_xtal_freq: u32,
    ppm: i32,
    sample_rate: u32,
    center_freq_hz: u64,
    direct_sampling_mode: DirectSamplingMode,
    direct_sampling_hw: u8, // 0=off, 1=I, 2=Q
    rf_band_path: RfBandPath,
    v4_upconverter_active: bool,
    v4_notch_filter: bool,
    bias_tee: bool,
    rtl_agc: bool,
    gain_auto: bool,
    gain_tenths_db: i32,
    r82xx_regs: [u8; 27],
    r82xx_has_lock: bool,
}

impl RtlSdrUsb {
    pub async fn open(device_index: usize, model_override: HardwareModel) -> Result<Self> {
        let mut matched = Vec::new();
        for dev in nusb::list_devices().context("Failed to enumerate USB devices")? {
            for &(vid, pid, desc) in KNOWN_DEVICES {
                if dev.vendor_id() == vid && dev.product_id() == pid {
                    matched.push((dev, desc));
                    break;
                }
            }
        }

        if matched.is_empty() {
            bail!(
                "No RTL-SDR USB device found (on Windows run the automatic WinUSB installer from Settings or Startup Panel)"
            );
        }

        let (dev_info, fallback_desc) = matched
            .into_iter()
            .nth(device_index)
            .ok_or_else(|| anyhow!("RTL-SDR device index {} not found", device_index))?;

        let mfg = dev_info.manufacturer_string().unwrap_or("Realtek");
        let prod = dev_info.product_string().unwrap_or(fallback_desc);
        let serial = dev_info.serial_number().unwrap_or("00000001");
        let string_model = infer_model_from_strings(mfg, prod);
        let device_name = format!("{} {} (SN:{})", mfg, prod, serial);

        let device = dev_info
            .open()
            .context("Failed to open RTL-SDR USB device (on Windows ensure WinUSB driver is installed)")?;

        #[cfg(target_os = "linux")]
        let iface = match device.detach_and_claim_interface(0) {
            Ok(i) => i,
            Err(detach_err) => match device.claim_interface(0) {
                Ok(i) => i,
                Err(claim_err) => {
                    let is_busy = matches!(
                        claim_err.raw_os_error().or_else(|| detach_err.raw_os_error()),
                        Some(16) // EBUSY
                    );
                    if is_busy {
                        bail!(
                            "Interfejs USB 0 RTL-SDR jest zajęty (EBUSY: {}) — inny proces (np. dump1090-mutability, rtl_tcp, rtl_433) lub sterownik jądra dvb_usb_rtl28xxu blokuje odbiornik. Uruchom: sudo systemctl disable --now dump1090-mutability; sudo modprobe -r dvb_usb_rtl28xxu rtl2832_sdr rtl2832; sudo mandarinsdr-ctl restart",
                            claim_err
                        );
                    }
                    bail!(
                        "Failed to detach kernel dvb_usb_rtl28xxu driver and claim USB interface 0 ({} / {})",
                        detach_err,
                        claim_err
                    );
                }
            },
        };

        #[cfg(not(target_os = "linux"))]
        let iface = device
            .claim_interface(0)
            .context("Failed to claim USB interface 0 (WinUSB driver required on Windows)")?;

        let mut sdr = Self {
            iface,
            device_name,
            tuner_chip: TunerChip::R820T2,
            tuner_i2c_addr: R820T_I2C_ADDR,
            is_blog_v4: false,
            detected_model: HardwareModel::BlogV3,
            rtl_xtal_freq: DEF_RTL_XTAL_FREQ,
            tuner_xtal_freq: DEF_RTL_XTAL_FREQ,
            ppm: 0,
            sample_rate: 2_048_000,
            center_freq_hz: 100_000_000,
            direct_sampling_mode: DirectSamplingMode::AutoHf,
            direct_sampling_hw: 0,
            rf_band_path: RfBandPath::QuadratureR820T2,
            v4_upconverter_active: false,
            v4_notch_filter: true,
            bias_tee: false,
            rtl_agc: false,
            gain_auto: true,
            gain_tenths_db: 297,
            r82xx_regs: R82XX_INIT_ARRAY,
            r82xx_has_lock: false,
        };

        sdr.init_baseband().await?;
        sdr.detect_tuner_and_model(model_override, string_model).await?;
        sdr.init_r82xx().await?;
        sdr.set_sample_rate(sdr.sample_rate).await?;
        sdr.set_center_freq(sdr.center_freq_hz).await?;
        sdr.set_gain_auto(true).await?;
        sdr.reset_buffer().await?;

        info!(
            "Initialized {} | Model: {:?} | Tuner: {:?} @ I2C {:#04x} | XTAL: {} Hz | PLL lock: {}",
            sdr.device_name,
            sdr.detected_model,
            sdr.tuner_chip,
            sdr.tuner_i2c_addr,
            sdr.tuner_xtal_freq,
            sdr.r82xx_has_lock
        );
        Ok(sdr)
    }

    async fn detect_tuner_and_model(
        &mut self,
        model_override: HardwareModel,
        string_model: HardwareModel,
    ) -> Result<()> {
        self.set_i2c_repeater(true).await?;

        // Osmocom rtlsdr_i2c_read_reg(addr, 0x00) == 0x69 (raw byte, NO bit-reversal on reg 0x00 check!)
        // If product strings say Blog V4, probe R828D (0x74) first to avoid unnecessary NACK on 0x34.
        let (probe_r828d, probe_r820t) = if string_model == HardwareModel::BlogV4 || model_override == HardwareModel::BlogV4 {
            let p74 = self.i2c_read_reg(R828D_I2C_ADDR, 0x00).await.ok();
            let p34 = if p74 == Some(R82XX_CHECK_VAL) {
                None
            } else {
                self.i2c_read_reg(R820T_I2C_ADDR, 0x00).await.ok()
            };
            (p74, p34)
        } else {
            let p34 = self.i2c_read_reg(R820T_I2C_ADDR, 0x00).await.ok();
            let p74 = if p34 == Some(R82XX_CHECK_VAL) {
                None
            } else {
                self.i2c_read_reg(R828D_I2C_ADDR, 0x00).await.ok()
            };
            (p74, p34)
        };

        self.set_i2c_repeater(false).await?;

        debug!(
            "Tuner I2C probe: 0x34={:?}, 0x74={:?}, string_model={:?}, override={:?}",
            probe_r820t, probe_r828d, string_model, model_override
        );

        let detected_r828d = probe_r828d == Some(R82XX_CHECK_VAL)
            || (probe_r820t != Some(R82XX_CHECK_VAL)
                && (model_override == HardwareModel::BlogV4 || string_model == HardwareModel::BlogV4));

        if detected_r828d {
            self.tuner_chip = TunerChip::R828D;
            self.tuner_i2c_addr = R828D_I2C_ADDR;
            let is_v4 = match model_override {
                HardwareModel::BlogV4 => true,
                HardwareModel::BlogV3 => false,
                HardwareModel::Auto => {
                    string_model == HardwareModel::BlogV4
                        || self.device_name.to_ascii_lowercase().contains("blog")
                }
            };
            self.is_blog_v4 = is_v4;
            if is_v4 {
                self.detected_model = HardwareModel::BlogV4;
                self.tuner_xtal_freq = DEF_RTL_XTAL_FREQ; // 28.8 MHz TCXO on Blog V4!
                self.rf_band_path = RfBandPath::V4VhfCable1;
                info!("Detected RTL-SDR Blog V4 (R828D @ 0x74, 28.8 MHz TCXO + HF Upconverter)");
            } else {
                self.detected_model = HardwareModel::BlogV3;
                self.tuner_xtal_freq = R828D_GENERIC_XTAL_FREQ;
                self.rf_band_path = RfBandPath::QuadratureR820T2;
                info!("Detected generic R828D tuner @ 0x74 (16 MHz XTAL)");
            }
        } else if probe_r820t == Some(R82XX_CHECK_VAL) {
            self.tuner_chip = TunerChip::R820T2;
            self.tuner_i2c_addr = R820T_I2C_ADDR;
            self.is_blog_v4 = false;
            self.detected_model = HardwareModel::BlogV3;
            self.tuner_xtal_freq = DEF_RTL_XTAL_FREQ;
            self.rf_band_path = RfBandPath::QuadratureR820T2;
            info!("Detected RTL-SDR Blog V3 / R820T2 tuner @ 0x34 (28.8 MHz TCXO)");
        } else {
            bail!(
                "Nie wykryto obsługiwanej głowicy R820T2 (0x34={:?}) ani R828D (0x74={:?})",
                probe_r820t,
                probe_r828d
            );
        }

        Ok(())
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    // ---- Low-level RTL2832U USB register helpers ----

    async fn ctrl_write(&self, value: u16, index: u16, data: &[u8]) -> Result<()> {
        let res = self
            .iface
            .control_out(ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: 0,
                value,
                index,
                data,
            })
            .await;
        res.status.map_err(|e| {
            anyhow!(
                "USB control write failed (val={:#06x} idx={:#06x}): {}",
                value,
                index,
                e
            )
        })
    }

    async fn ctrl_read(&self, value: u16, index: u16, len: usize) -> Result<Vec<u8>> {
        let res = self
            .iface
            .control_in(ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: 0,
                value,
                index,
                length: len as u16,
            })
            .await;
        res.status.map_err(|e| {
            anyhow!(
                "USB control read failed (val={:#06x} idx={:#06x}): {}",
                value,
                index,
                e
            )
        })?;
        Ok(res.data)
    }

    async fn write_reg(&self, block: u16, addr: u16, val: u16, len: usize) -> Result<()> {
        let index = (block << 8) | 0x10;
        let data = if len == 1 {
            vec![(val & 0xff) as u8]
        } else {
            vec![(val >> 8) as u8, (val & 0xff) as u8]
        };
        self.ctrl_write(addr, index, &data).await
    }

    async fn read_reg(&self, block: u16, addr: u16, len: usize) -> Result<u16> {
        let index = block << 8;
        let data = self.ctrl_read(addr, index, len).await?;
        if len == 1 {
            Ok(data[0] as u16)
        } else {
            Ok(((data[1] as u16) << 8) | (data[0] as u16))
        }
    }

    async fn demod_write_reg(&self, page: u16, addr: u16, val: u16, len: usize) -> Result<()> {
        let index = 0x10 | page;
        let value = (addr << 8) | 0x20;
        let data = if len == 1 {
            vec![(val & 0xff) as u8]
        } else {
            vec![(val >> 8) as u8, (val & 0xff) as u8]
        };
        self.ctrl_write(value, index, &data).await?;
        let _ = self.demod_read_reg(0x0a, 0x01, 1).await;
        Ok(())
    }

    async fn demod_read_reg(&self, page: u16, addr: u16, len: usize) -> Result<u16> {
        let value = (addr << 8) | 0x20;
        let data = self.ctrl_read(value, page, len).await?;
        if len == 1 {
            Ok(data[0] as u16)
        } else {
            Ok(((data[1] as u16) << 8) | (data[0] as u16))
        }
    }

    async fn set_i2c_repeater(&self, on: bool) -> Result<()> {
        self.demod_write_reg(1, 0x01, if on { 0x18 } else { 0x10 }, 1)
            .await
    }

    async fn i2c_write(&self, i2c_addr: u16, data: &[u8]) -> Result<()> {
        let index = (IICB << 8) | 0x10;
        self.ctrl_write(i2c_addr, index, data).await
    }

    async fn i2c_read(&self, i2c_addr: u16, len: usize) -> Result<Vec<u8>> {
        let index = IICB << 8;
        self.ctrl_read(i2c_addr, index, len).await
    }

    async fn i2c_read_reg(&self, i2c_addr: u16, reg: u8) -> Result<u8> {
        self.i2c_write(i2c_addr, &[reg]).await?;
        let data = self.i2c_read(i2c_addr, 1).await?;
        data.first()
            .copied()
            .ok_or_else(|| anyhow!("Empty I2C register read"))
    }

    async fn set_fir(&self) -> Result<()> {
        let mut fir = [0u8; 20];
        for i in 0..8 {
            fir[i] = FIR_DEFAULT[i] as i8 as u8;
        }
        for i in (0..8).step_by(2) {
            let val0 = FIR_DEFAULT[8 + i];
            let val1 = FIR_DEFAULT[8 + i + 1];
            fir[8 + i * 3 / 2] = (val0 >> 4) as u8;
            fir[8 + i * 3 / 2 + 1] = (((val0 & 0x0f) << 4) | ((val1 >> 8) & 0x0f)) as u8;
            fir[8 + i * 3 / 2 + 2] = (val1 & 0xff) as u8;
        }
        for (i, &b) in fir.iter().enumerate() {
            self.demod_write_reg(1, 0x1c + i as u16, b as u16, 1)
                .await?;
        }
        Ok(())
    }

    async fn init_baseband(&self) -> Result<()> {
        self.write_reg(USBB, USB_SYSCTL, 0x09, 1).await?;
        self.write_reg(USBB, USB_EPA_MAXPKT, 0x0002, 2).await?;
        self.write_reg(USBB, USB_EPA_CTL, 0x1002, 2).await?;

        self.write_reg(SYSB, DEMOD_CTL_1, 0x22, 1).await?;
        self.write_reg(SYSB, DEMOD_CTL, 0xe8, 1).await?;

        self.demod_write_reg(1, 0x01, 0x14, 1).await?;
        self.demod_write_reg(1, 0x01, 0x10, 1).await?;

        self.demod_write_reg(1, 0x15, 0x00, 1).await?;
        self.demod_write_reg(1, 0x16, 0x0000, 2).await?;

        for i in 0..6 {
            self.demod_write_reg(1, 0x16 + i, 0x00, 1).await?;
        }

        self.set_fir().await?;
        self.demod_write_reg(0, 0x19, 0x05, 1).await?;
        self.demod_write_reg(1, 0x93, 0xf0, 1).await?;
        self.demod_write_reg(1, 0x94, 0x0f, 1).await?;
        self.demod_write_reg(1, 0x11, 0x00, 1).await?;
        self.demod_write_reg(1, 0x04, 0x00, 1).await?;
        self.demod_write_reg(0, 0x61, 0x60, 1).await?;
        self.demod_write_reg(0, 0x06, 0x80, 1).await?;
        self.demod_write_reg(1, 0xb1, 0x1b, 1).await?;
        self.demod_write_reg(0, 0x0d, 0x83, 1).await?;

        self.set_if_freq(R82XX_IF_FREQ).await?;
        self.demod_write_reg(1, 0x15, 0x01, 1).await?;
        Ok(())
    }

    async fn reset_buffer(&self) -> Result<()> {
        self.write_reg(USBB, USB_EPA_CTL, 0x1002, 2).await?;
        self.write_reg(USBB, USB_EPA_CTL, 0x0000, 2).await?;
        Ok(())
    }

    fn effective_rtl_xtal(&self) -> f64 {
        self.rtl_xtal_freq as f64 * (1.0 + self.ppm as f64 / 1_000_000.0)
    }

    fn effective_tuner_xtal(&self) -> f64 {
        self.tuner_xtal_freq as f64 * (1.0 + self.ppm as f64 / 1_000_000.0)
    }

    async fn set_if_freq(&self, freq: u32) -> Result<()> {
        let rtl_xtal = self.effective_rtl_xtal();
        let if_freq = -((freq as f64 * (1u64 << 22) as f64) / rtl_xtal) as i32;
        self.demod_write_reg(1, 0x19, ((if_freq >> 16) & 0x3f) as u16, 1)
            .await?;
        self.demod_write_reg(1, 0x1a, ((if_freq >> 8) & 0xff) as u16, 1)
            .await?;
        self.demod_write_reg(1, 0x1b, (if_freq & 0xff) as u16, 1)
            .await?;
        Ok(())
    }

    // ---- R820T2 (V3) & R828D (V4) Unified Tuner Driver ----

    async fn r82xx_write_reg(&mut self, reg: u8, val: u8) -> Result<()> {
        if reg >= 0x05 && (reg as usize - 5) < self.r82xx_regs.len() {
            self.r82xx_regs[(reg - 5) as usize] = val;
        }
        self.i2c_write(self.tuner_i2c_addr, &[reg, val]).await
    }

    async fn r82xx_write_reg_mask(&mut self, reg: u8, val: u8, bit_mask: u8) -> Result<()> {
        let idx = (reg as usize).saturating_sub(5);
        let cur = self.r82xx_regs.get(idx).copied().unwrap_or(0);
        let new_val = (cur & !bit_mask) | (val & bit_mask);
        self.r82xx_write_reg(reg, new_val).await
    }

    async fn r82xx_read(&self, len: usize) -> Result<Vec<u8>> {
        let raw = self.i2c_read(self.tuner_i2c_addr, len).await?;
        Ok(raw.into_iter().map(|b| b.reverse_bits()).collect())
    }

    async fn init_r82xx(&mut self) -> Result<()> {
        self.set_i2c_repeater(true).await?;

        // Write initial register table 0x05..=0x1f one register at a time
        // (RTL2832U hardware I2C repeater FIFO max packet size is 8 bytes!)
        self.r82xx_regs = R82XX_INIT_ARRAY;
        for (i, &val) in R82XX_INIT_ARRAY.iter().enumerate() {
            self.r82xx_write_reg(0x05 + i as u8, val).await?;
        }

        self.r82xx_write_reg_mask(0x0c, 0x00, 0x0f).await?;
        self.r82xx_write_reg_mask(0x13, 49, 0x3f).await?;
        self.r82xx_write_reg_mask(0x1d, 0x00, 0x38).await?;
        self.r82xx_write_reg_mask(0x0a, 0x10 | 0x0b, 0x1f).await?;
        self.r82xx_write_reg_mask(0x0b, 0x6b, 0xef).await?;
        self.r82xx_write_reg_mask(0x06, 0x20, 0x30).await?;
        self.r82xx_write_reg_mask(0x10, 0x00, 0x03).await?;
        self.r82xx_write_reg_mask(0x17, 0x30, 0x30).await?;
        self.r82xx_write_reg_mask(0x18, 0x40, 0x08).await?;
        self.r82xx_write_reg_mask(0x1d, 0x00, 0x38).await?;
        self.r82xx_write_reg_mask(0x1c, 0x24, 0x04).await?;
        self.r82xx_write_reg_mask(0x1e, 0x0e, 0x0e).await?;
        self.r82xx_write_reg_mask(0x1a, 0x00, 0x30).await?;
        self.r82xx_write_reg_mask(0x05, 0x00, 0x80).await?;
        self.r82xx_write_reg_mask(0x07, 0x10, 0x10).await?;

        // R828D specific: ensure clock out / input switch defaults clean
        if self.tuner_chip == TunerChip::R828D {
            self.r82xx_write_reg_mask(0x05, 0x40, 0x60).await?; // Default CABLE1 (VHF)
            self.r82xx_write_reg_mask(0x06, 0x00, 0x40).await?;
        }

        self.set_i2c_repeater(false).await?;
        Ok(())
    }

    /// Configures the RTL-SDR Blog V4 R828D triplexer input pins & notch filter for the target band.
    /// Returns the RF frequency that the R828D PLL must tune to (including +28.8 MHz HF upconversion!).
    async fn r828d_select_v4_band(&mut self, freq_hz: u64) -> Result<u64> {
        let (reg05_in, reg06_in, rf_freq, path, upconv) = if freq_hz < V4_UPCONVERTER_OFFSET_HZ {
            // ELF / VLF / LF / MF / HF Band (50 Hz - 28.8 MHz): CABLE2 input + active 28.8 MHz upconverter
            (
                0x00u8,
                0x40u8,
                freq_hz + V4_UPCONVERTER_OFFSET_HZ,
                RfBandPath::V4HfUpconverter,
                true,
            )
        } else if freq_hz < 250_000_000 {
            // VHF Band (28.8 MHz - 250 MHz): CABLE1 input
            (0x40u8, 0x00u8, freq_hz, RfBandPath::V4VhfCable1, false)
        } else {
            // UHF / L-Band (>= 250 MHz): AIR_IN input
            (0x00u8, 0x00u8, freq_hz, RfBandPath::V4UhfAir, false)
        };

        self.rf_band_path = path;
        self.v4_upconverter_active = upconv;

        // Switch R828D RF input pins (bits 6:5 of reg 0x05, bit 6 of reg 0x06)
        self.r82xx_write_reg_mask(0x05, reg05_in, 0x60).await?;
        self.r82xx_write_reg_mask(0x06, reg06_in, 0x40).await?;

        // V4 notch filter control (open-drain bit 3 of reg 0x17)
        let notch_bit = if self.v4_notch_filter { 0x00 } else { 0x08 };
        self.r82xx_write_reg_mask(0x17, notch_bit, 0x08).await?;

        Ok(rf_freq)
    }

    async fn r82xx_set_mux(&mut self, freq_khz: u32) -> Result<()> {
        let freq_mhz = freq_khz / 1000;
        let (open_d, rf_mux_ploy, tf_c) = match freq_mhz {
            0..=49 => (0x08, 0x02, 0xdf),
            50..=54 => (0x08, 0x02, 0xbe),
            55..=59 => (0x08, 0x02, 0x8b),
            60..=64 => (0x08, 0x02, 0x7b),
            65..=69 => (0x08, 0x02, 0x69),
            70..=74 => (0x08, 0x02, 0x58),
            75..=89 => (0x00, 0x02, 0x44),
            90..=109 => (0x00, 0x02, 0x34),
            110..=139 => (0x00, 0x02, 0x24),
            140..=179 => (0x00, 0x02, 0x14),
            180..=249 => (0x00, 0x02, 0x13),
            250..=279 => (0x00, 0x02, 0x11),
            280..=309 => (0x00, 0x02, 0x00),
            310..=587 => (0x00, 0x41, 0x00),
            _ => (0x00, 0x40, 0x00),
        };

        if !self.is_blog_v4 {
            self.r82xx_write_reg_mask(0x17, open_d, 0x08).await?;
        }
        self.r82xx_write_reg_mask(0x1a, rf_mux_ploy, 0xc3).await?;
        self.r82xx_write_reg(0x1b, tf_c).await?;
        self.r82xx_write_reg_mask(0x10, 0x00, 0x0b).await?;
        self.r82xx_write_reg_mask(0x08, 0x00, 0x3f).await?;
        self.r82xx_write_reg_mask(0x09, 0x00, 0x3f).await?;
        Ok(())
    }

    async fn r82xx_set_pll(&mut self, lo_freq_hz: u64) -> Result<()> {
        let pll_ref = self.effective_tuner_xtal();
        let vco_min: u64 = 1_770_000_000;
        let vco_max: u64 = vco_min * 2;
        let vco_power_ref: u8 = if self.tuner_chip == TunerChip::R828D { 1 } else { 2 };

        // refdiv2 = 0 (use full 28.8 MHz reference), PLL autotune = 128 kHz, VCO current = normal
        self.r82xx_write_reg_mask(0x10, 0x00, 0x10).await?;
        self.r82xx_write_reg_mask(0x1a, 0x00, 0x0c).await?;
        self.r82xx_write_reg_mask(0x12, 0x80, 0xe0).await?;

        // Find mix_div power of 2 such that lo_freq * mix_div is strictly within [vco_min, vco_max]
        let mut mix_div: u64 = 2;
        let mut div_num: u8 = 0;
        while mix_div <= 64 {
            let vco = lo_freq_hz.saturating_mul(mix_div);
            if vco >= vco_min && vco < vco_max {
                break;
            }
            mix_div <<= 1;
            div_num += 1;
        }
        div_num = div_num.min(5);

        // Apply VCO fine-tune adjustment ONLY if the resulting VCO frequency remains inside [vco_min, vco_max]
        if let Ok(status) = self.r82xx_read(5).await {
            let vco_fine_tune = (status.get(4).copied().unwrap_or(0) & 0x30) >> 4;
            let candidate = if vco_fine_tune > vco_power_ref {
                div_num.saturating_sub(1)
            } else if vco_fine_tune < vco_power_ref {
                div_num.saturating_add(1).min(5)
            } else {
                div_num
            };
            let cand_vco = lo_freq_hz.saturating_mul(1u64 << (candidate + 1));
            if cand_vco >= vco_min && cand_vco < vco_max {
                div_num = candidate;
            }
        }

        self.r82xx_write_reg_mask(0x10, div_num << 5, 0xe0).await?;

        let vco_freq = lo_freq_hz as f64 * (1u64 << (div_num + 1)) as f64;
        let pll_ref_2 = pll_ref * 2.0;
        let nint_f = (vco_freq / pll_ref_2).floor();
        let nint = nint_f as u32;
        let vco_fra = vco_freq - nint_f * pll_ref_2;

        let ni = (nint.saturating_sub(13)) / 4;
        let si = nint.saturating_sub(4 * ni + 13);
        let reg14 = (ni.min(63) as u8) | (((si & 0x03) as u8) << 6);
        self.r82xx_write_reg(0x14, reg14).await?;

        let sdm: u16 = ((vco_fra / pll_ref_2) * 65536.0).round() as u16;
        if sdm == 0 {
            self.r82xx_write_reg_mask(0x12, 0x08, 0x08).await?;
        } else {
            self.r82xx_write_reg_mask(0x12, 0x00, 0x08).await?;
        }
        self.r82xx_write_reg(0x16, (sdm >> 8) as u8).await?;
        self.r82xx_write_reg(0x15, (sdm & 0xff) as u8).await?;

        self.r82xx_has_lock = false;
        for attempt in 0..2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if let Ok(r) = self.r82xx_read(3).await {
                if (r.get(2).copied().unwrap_or(0) & 0x40) != 0 {
                    self.r82xx_has_lock = true;
                    break;
                }
            }
            if attempt == 0 {
                self.r82xx_write_reg_mask(0x12, 0x60, 0xe0).await?;
            }
        }
        self.r82xx_write_reg_mask(0x1a, 0x08, 0x08).await?;
        Ok(())
    }

    // ---- High-level Hardware Control API ----

    async fn apply_direct_sampling_hw(&mut self, hw_mode: u8) -> Result<()> {
        if self.direct_sampling_hw == hw_mode {
            return Ok(());
        }
        self.direct_sampling_hw = hw_mode;

        if hw_mode > 0 {
            self.demod_write_reg(0, 0x19, 0x05, 1).await?;
            self.demod_write_reg(1, 0xb1, 0x1a, 1).await?;
            self.demod_write_reg(1, 0x15, 0x00, 1).await?;
            let adc_reg = if hw_mode == 2 { 0x90 } else { 0x80 };
            self.demod_write_reg(0, 0x06, adc_reg, 1).await?;
            info!(
                "RTL-SDR V3 Direct Sampling ENABLED ({})",
                if hw_mode == 2 { "Q-branch HF" } else { "I-branch" }
            );
        } else {
            self.demod_write_reg(0, 0x06, 0x80, 1).await?;
            self.demod_write_reg(1, 0xb1, 0x1b, 1).await?;
            self.set_if_freq(R82XX_IF_FREQ).await?;
            self.demod_write_reg(1, 0x15, 0x01, 1).await?;
            info!("Quadrature Tuner mode restored");
        }
        Ok(())
    }

    pub async fn set_direct_sampling(&mut self, mode: DirectSamplingMode) -> Result<()> {
        self.direct_sampling_mode = mode;
        let freq = self.center_freq_hz;
        self.set_center_freq(freq).await
    }

    pub async fn set_v4_notch_filter(&mut self, enabled: bool) -> Result<()> {
        self.v4_notch_filter = enabled;
        if self.is_blog_v4 {
            let freq = self.center_freq_hz;
            self.set_center_freq(freq).await?;
        }
        Ok(())
    }

    pub async fn set_center_freq(&mut self, freq_hz: u64) -> Result<()> {
        const R82XX_MAX_RF_HZ: u64 = 1_766_000_000;
        let freq_hz = freq_hz.clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
        self.center_freq_hz = freq_hz;

        // RTL-SDR Blog V4 uses its built-in 28.8 MHz HF Upconverter instead of Direct Sampling!
        let target_ds_hw = if self.is_blog_v4 {
            match self.direct_sampling_mode {
                DirectSamplingMode::IBranch => 1,
                DirectSamplingMode::QBranch => 2,
                DirectSamplingMode::Off | DirectSamplingMode::AutoHf => 0,
            }
        } else {
            match self.direct_sampling_mode {
                DirectSamplingMode::Off => 0,
                DirectSamplingMode::IBranch => 1,
                DirectSamplingMode::QBranch => 2,
                DirectSamplingMode::AutoHf => {
                    if freq_hz < 24_000_000 { 2 } else { 0 }
                }
            }
        };

        self.apply_direct_sampling_hw(target_ds_hw).await?;

        if target_ds_hw > 0 {
            self.v4_upconverter_active = false;
            self.rf_band_path = if target_ds_hw == 2 {
                RfBandPath::V3DirectSamplingQ
            } else {
                RfBandPath::V3DirectSamplingI
            };
            let xtal = self.rtl_xtal_freq as u64;
            let half = xtal / 2;
            let (eff_freq, invert) = if freq_hz <= half {
                (freq_hz as u32, false)
            } else {
                ((xtal.saturating_sub(freq_hz)) as u32, true)
            };
            self.demod_write_reg(1, 0x15, if invert { 0x01 } else { 0x00 }, 1)
                .await?;
            self.set_if_freq(eff_freq).await?;
        } else {
            self.set_i2c_repeater(true).await?;
            let effective_rf_hz = if self.is_blog_v4 {
                self.r828d_select_v4_band(freq_hz).await?
            } else {
                self.rf_band_path = RfBandPath::QuadratureR820T2;
                self.v4_upconverter_active = false;
                freq_hz
            };
            let pll_rf_hz = if effective_rf_hz > R82XX_MAX_RF_HZ {
                warn!(
                    "Żądana częstotliwość {} Hz przekracza fizyczny limit syntezera R82xx ({} Hz); utrzymywanie górnego zakresu tunera",
                    effective_rf_hz, R82XX_MAX_RF_HZ
                );
                R82XX_MAX_RF_HZ
            } else {
                effective_rf_hz
            };
            let lo_freq = pll_rf_hz + R82XX_IF_FREQ as u64;
            self.r82xx_set_mux((pll_rf_hz / 1000) as u32).await?;
            self.r82xx_set_pll(lo_freq).await?;
            self.set_i2c_repeater(false).await?;
        }

        Ok(())
    }

    pub async fn set_sample_rate(&mut self, rate: u32) -> Result<()> {
        let rate = rate.clamp(225_001, 3_200_000);
        let xtal = self.effective_rtl_xtal();
        let rsamp_ratio = ((xtal * (1u64 << 22) as f64) / rate as f64) as u32;
        let rsamp_ratio = rsamp_ratio & 0x0fff_fffc;
        let real_rate = ((xtal * (1u64 << 22) as f64) / rsamp_ratio as f64).round() as u32;
        self.sample_rate = real_rate;

        self.demod_write_reg(1, 0x9f, (rsamp_ratio >> 16) as u16, 2)
            .await?;
        self.demod_write_reg(1, 0xa1, (rsamp_ratio & 0xffff) as u16, 2)
            .await?;

        self.demod_write_reg(1, 0x01, 0x14, 1).await?;
        self.demod_write_reg(1, 0x01, 0x10, 1).await?;
        Ok(())
    }

    pub async fn set_ppm(&mut self, ppm: i32) -> Result<()> {
        self.ppm = ppm.clamp(-500, 500);
        let rate = self.sample_rate;
        let freq = self.center_freq_hz;
        self.set_sample_rate(rate).await?;
        self.set_center_freq(freq).await?;
        Ok(())
    }

    pub async fn set_gain_auto(&mut self, auto: bool) -> Result<()> {
        self.gain_auto = auto;
        self.set_i2c_repeater(true).await?;
        if auto {
            self.r82xx_write_reg_mask(0x05, 0x00, 0x10).await?;
            self.r82xx_write_reg_mask(0x07, 0x10, 0x10).await?;
            self.r82xx_write_reg_mask(0x0c, 0x0b, 0x9f).await?;
        } else {
            let g = self.gain_tenths_db;
            self.set_i2c_repeater(false).await?;
            return self.set_gain_tenths_db(g).await;
        }
        self.set_i2c_repeater(false).await?;
        Ok(())
    }

    pub async fn set_gain_tenths_db(&mut self, target_tenths_db: i32) -> Result<()> {
        let mut best_idx = 0usize;
        let mut best_diff = i32::MAX;
        for (i, &g) in R820T_GAINS_TENTHS_DB.iter().enumerate() {
            let diff = (g - target_tenths_db).abs();
            if diff < best_diff {
                best_diff = diff;
                best_idx = i;
            }
        }
        self.gain_auto = false;
        self.gain_tenths_db = R820T_GAINS_TENTHS_DB[best_idx];

        let lna_idx = ((best_idx * 15) / (R820T_GAINS_TENTHS_DB.len() - 1)).min(15) as u8;
        let mix_idx = ((best_idx * 15) / (R820T_GAINS_TENTHS_DB.len() - 1)).min(15) as u8;

        self.set_i2c_repeater(true).await?;
        self.r82xx_write_reg_mask(0x05, 0x10, 0x10).await?;
        self.r82xx_write_reg_mask(0x07, 0x00, 0x10).await?;
        self.r82xx_write_reg_mask(0x0c, 0x08, 0x9f).await?;
        self.r82xx_write_reg_mask(0x05, lna_idx, 0x0f).await?;
        self.r82xx_write_reg_mask(0x07, mix_idx, 0x0f).await?;
        self.set_i2c_repeater(false).await?;
        Ok(())
    }

    pub async fn set_rtl_agc(&mut self, on: bool) -> Result<()> {
        self.rtl_agc = on;
        self.demod_write_reg(0, 0x19, if on { 0x25 } else { 0x05 }, 1)
            .await
    }

    /// RTL-SDR Blog V3 & V4 4.5V Bias-Tee control (GPIO 0)
    pub async fn set_bias_tee(&mut self, on: bool) -> Result<()> {
        self.bias_tee = on;
        let mask: u16 = 1 << 0;
        let gpd = self.read_reg(SYSB, GPD, 1).await?;
        self.write_reg(SYSB, GPD, gpd & !mask, 1).await?;
        let gpoe = self.read_reg(SYSB, GPOE, 1).await?;
        self.write_reg(SYSB, GPOE, gpoe | mask, 1).await?;
        let gpo = self.read_reg(SYSB, GPO, 1).await?;
        let new_gpo = if on { gpo | mask } else { gpo & !mask };
        self.write_reg(SYSB, GPO, new_gpo, 1).await?;
        warn!(
            "RTL-SDR {} Bias-Tee 4.5V {}",
            if self.is_blog_v4 { "V4" } else { "V3" },
            if on { "ENABLED" } else { "DISABLED" }
        );
        Ok(())
    }

    pub fn snapshot_state(&self, dropped_blocks: u64, blocks_per_sec: f32) -> HardwareState {
        HardwareState {
            connected: true,
            error_message: None,
            backend: if self.is_blog_v4 {
                "rtlsdr-v4-usb".to_string()
            } else {
                "rtlsdr-v3-usb".to_string()
            },
            device_name: self.device_name.clone(),
            detected_model: self.detected_model,
            tuner_chip: self.tuner_chip,
            rf_band_path: self.rf_band_path,
            is_blog_v4: self.is_blog_v4,
            v4_upconverter_active: self.v4_upconverter_active,
            v4_notch_filter: self.v4_notch_filter,
            center_freq_hz: self.center_freq_hz,
            sample_rate: self.sample_rate,
            gain_auto: self.gain_auto,
            gain_tenths_db: self.gain_tenths_db,
            ppm: self.ppm,
            direct_sampling: self.direct_sampling_mode,
            direct_sampling_active: self.direct_sampling_hw > 0,
            bias_tee: self.bias_tee,
            rtl_agc: self.rtl_agc,
            available_gains_tenths_db: R820T_GAINS_TENTHS_DB.to_vec(),
            dropped_blocks,
            blocks_per_sec,
        }
    }

    pub async fn run_loop(
        mut self,
        mut cmd_rx: mpsc::Receiver<HardwareCommand>,
        iq_tx: broadcast::Sender<IqBlock>,
        shared_state: Arc<RwLock<HardwareState>>,
    ) {
        const BLOCK_BYTES: usize = 65_536;
        const QUEUE_DEPTH: usize = 12;

        let mut queue = self.iface.bulk_in_queue(0x81);
        for _ in 0..QUEUE_DEPTH {
            queue.submit(RequestBuffer::new(BLOCK_BYTES));
        }

        let mut seq: u64 = 0;
        let mut dropped: u64 = 0;
        let mut stat_window_start = Instant::now();
        let mut stat_blocks: u32 = 0;

        *shared_state.write() = self.snapshot_state(0, 0.0);

        loop {
            tokio::select! {
                biased;

                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(cmd) => {
                            let res = match cmd {
                                HardwareCommand::SetCenterFreq(f) => self.set_center_freq(f).await,
                                HardwareCommand::SetSampleRate(r) => self.set_sample_rate(r).await,
                                HardwareCommand::SetGainAuto(a) => self.set_gain_auto(a).await,
                                HardwareCommand::SetGainTenthsDb(g) => self.set_gain_tenths_db(g).await,
                                HardwareCommand::SetPpm(p) => self.set_ppm(p).await,
                                HardwareCommand::SetDirectSampling(m) => self.set_direct_sampling(m).await,
                                HardwareCommand::SetBiasTee(on) => self.set_bias_tee(on).await,
                                HardwareCommand::SetRtlAgc(on) => self.set_rtl_agc(on).await,
                                HardwareCommand::SetV4NotchFilter(on) => self.set_v4_notch_filter(on).await,
                            };
                            if let Err(e) = res {
                                warn!("RTL-SDR USB command error: {}", e);
                            }
                            let bps = shared_state.read().blocks_per_sec;
                            *shared_state.write() = self.snapshot_state(dropped, bps);
                        }
                        None => break,
                    }
                }

                completion = queue.next_complete() => {
                    match completion.status {
                        Ok(()) => {
                            let buf = completion.data;
                            queue.submit(RequestBuffer::new(BLOCK_BYTES));

                            if !buf.is_empty() {
                                seq += 1;
                                stat_blocks += 1;
                                let block = IqBlock {
                                    samples: Arc::new(buf),
                                    center_freq_hz: self.center_freq_hz,
                                    sample_rate: self.sample_rate,
                                    seq,
                                };
                                let _ = iq_tx.send(block);
                            }
                        }
                        Err(e) => {
                            dropped += 1;
                            warn!("USB bulk transfer error (dropped={}): {}", dropped, e);
                            queue.submit(RequestBuffer::new(BLOCK_BYTES));
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }

                    let elapsed = stat_window_start.elapsed().as_secs_f32();
                    if elapsed >= 1.0 {
                        let bps = stat_blocks as f32 / elapsed;
                        stat_blocks = 0;
                        stat_window_start = Instant::now();
                        *shared_state.write() = self.snapshot_state(dropped, bps);
                    }
                }
            }
        }
    }
}

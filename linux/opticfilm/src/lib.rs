// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Native Linux driver for the OpticFilm 8300i (07b3:181f).
//! Derived from Candela and pyopticfilm. See NOTICE and LICENSE.
mod asic;
mod calibration;
mod device;
mod error;
mod image;
mod motion;
mod registers;
mod regs;
#[cfg(test)]
mod sim;
mod tables;
mod trace;
mod usb;

use crate::{
    device::Device,
    error::bail,
    regs::*,
    tables::Mode,
    usb::{NusbTransport, Transport},
};
pub use error::{Error, Result};
use std::sync::Mutex;
use std::time::Duration;
pub use tables::RESOLUTIONS;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u16>,
    pub infrared: Option<Vec<u16>>,
}

/// Claim and release the two bulk endpoints without sending commands.
pub fn probe() -> Result<()> {
    NusbTransport::open().map(drop)
}

/// The callback receives 0–99. Return false to cancel. Once positioned, we
/// finish reading the active pass to allow automatic return, reporting
/// progress until parking. A cancelled RGB pass never starts infrared.
pub fn scan(dpi: u32, ir: bool, progress: impl FnMut(u32) -> bool) -> Result<Frame> {
    // The GUI opens a new USB handle on a worker thread for every frame.
    // Take ownership until both passes park. Any error drops all references.
    static CACHE: Mutex<Option<(nusb::DeviceId, Vec<calibration::Reference>)>> = Mutex::new(None);
    let mode = Mode::new(dpi)?;
    let previous = CACHE.lock().unwrap().take();
    let usb = NusbTransport::open()?;
    let id = usb.id;
    let mut device = Device::new(usb);
    if std::env::var_os("RAWMAKASE_NO_CALIBRATION_CACHE").is_none()
        && let Some((origin, references)) = previous
        && origin == id
    {
        device.references = references;
    }
    if std::env::var_os("RAWMAKASE_USB_TRACE").is_some() {
        device.asic.trace = trace::Trace::timed(Box::new(std::io::stderr()));
    }
    if !device.asic.is_usb2()? {
        bail!("Scanner reports USB 1.1. Check the USB connection.")
    }
    let frame = device.capture(mode, ir, progress)?;
    *CACHE.lock().unwrap() = Some((id, device.references));
    Ok(frame)
}

fn check(keep_going: bool) -> Result<()> {
    if !keep_going {
        return Err(Error::Stopped);
    }
    Ok(())
}

impl<T: Transport> Device<T> {
    fn capture(
        &mut self,
        mode: Mode,
        ir: bool,
        mut progress: impl FnMut(u32) -> bool,
    ) -> Result<Frame> {
        let mut pass = |infrared: bool, start: u32, end: u32| {
            check(progress(start))?;
            self.require_home()?;
            let result = self.pass(mode, infrared, |p| {
                progress(start + p * (end - start) / 100)
            });
            if result.is_err() {
                // Disarm if discovery, calibration or a feed failed before
                // automatic parking was armed. Never attempt a blind seek.
                let _ = self.asic.write(REG_01, 0x22);
                let _ = self.asic.write(REG_02, 0);
            }
            let closed = self.close();
            let samples = result?;
            closed?;
            Ok::<_, Error>(samples)
        };
        let rgb = pass(false, 0, if ir { 50 } else { 99 })?;
        let infrared = if ir { Some(pass(true, 50, 99)?) } else { None };
        Ok(Frame {
            width: mode.width(),
            height: mode.height(),
            rgb,
            infrared,
        })
    }

    fn pass(
        &mut self,
        mode: Mode,
        infrared: bool,
        mut progress: impl FnMut(u32) -> bool,
    ) -> Result<Vec<u16>> {
        // A fresh boot also clears the preceding pass's shading RAM.
        self.init()?;
        self.require_home()?;
        let flat = self.calibrate(mode, infrared, &mut progress)?;
        check(progress(10))?;
        self.setup_image(mode, infrared);
        self.position(mode)?;
        self.upload_slope(tables::SLOPE_FAST)?;
        self.upload_ramp(mode.period())?;
        self.write_frontend()?;
        self.asic.write_shadow()?;
        let result = self.acquire(mode, &mut progress);
        self.park()?;
        let raw = result?;
        check(progress(100))?;
        Ok(image::assemble(mode, &raw, flat.as_deref()))
    }

    fn setup_image(&mut self, mode: Mode, ir: bool) {
        let a = &mut self.asic;
        let firmware = a.shadow_get(0x36);
        a.shadow.clear();
        // Keep the calibrated front end and selected light. An incidental
        // write to 0x5e would commit a new value to the last analog channel.
        for &(reg, value) in tables::BOOT
            .iter()
            .chain(tables::MEMORY)
            .chain(tables::GPO)
            .chain(tables::SENSOR_REGS)
        {
            if !matches!(
                reg,
                REG_03 | REG_IR | REG_FE_INDEX | REG_FE_HIGH | REG_FE_LOW | REG_CLRCNT | REG_START
            ) {
                a.shadow.insert(reg, value);
            }
        }
        let clock = mode.timing.image;
        a.shadow.extend([
            (0x36, firmware),
            (REG_01, REG_01_SHDAREA | if ir { 0 } else { REG_01_DVDSET }),
            (REG_02, REG_02_MTRPWR | REG_02_AGOHOME),
            // The GL128 image pass streams 16-bit samples with the DEPTH8
            // register pair. Calibration strips use the DEPTH16 pair.
            (REG_DEPTH_A, DEPTH8_A),
            (REG_DEPTH_B, DEPTH8_B),
            (0x1d, 0x80 | mode.linesel()),
            (REG_DUMMY, clock.dummy),
            (REG_CLK_A, clock.clk_a),
            (REG_CLK_B, clock.clk_b),
        ]);
        a.shadow_set24(REG_LINCNT, mode.rows);
        a.shadow_set24(REG_LPERIOD, mode.timing.lperiod);
        a.shadow_set16(REG_DPISET, mode.dpi / 6);
        a.shadow_set24(REG_STRPIXEL, tables::FIRST);
        a.shadow_set24(REG_ENDPIXEL, tables::END);
        a.shadow_set24(REG_EXPOSURE, tables::EXPOSURE);
        a.shadow_set24(REG_FEEDL, 1);
    }

    fn acquire(&mut self, mode: Mode, progress: &mut impl FnMut(u32) -> bool) -> Result<Vec<u8>> {
        let a = &mut self.asic;
        a.write(REG_CLRCNT, CLRCNT_ALL)?;
        a.write(REG_01, a.shadow_get(REG_01) | REG_01_SCAN)?;
        a.write(REG_START, START_GO)?;
        let deadline = a.now() + Duration::from_secs(30);
        let mut cancelled = false;
        while a.valid_words()? == 0 {
            cancelled |= !progress(12);
            if a.now() >= deadline {
                bail!("No data from the image sensor")
            }
            a.sleep(Duration::from_millis(10));
        }
        let total = mode.width() as usize * mode.rows as usize * 6;
        a.read_stream(total, true, |done| {
            progress(12 + (done as u64 * 87 / total as u64) as u32) && !cancelled
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim::SimTransport;
    fn scanner() -> Device<SimTransport> {
        Device::new(SimTransport::default())
    }

    #[test]
    fn measured_full_frames_and_ramps() {
        for (dpi, feed, width, lines, period) in [
            (600, 13040, 864, 605, 625),
            (1200, 13112, 1728, 1209, 1250),
            (2400, 13124, 3456, 2417, 2500),
            (3600, 13126, 5184, 3625, 3750),
            (7200, 13128, 10368, 7253, 15000),
        ] {
            let m = Mode::new(dpi).unwrap();
            assert_eq!(
                (m.feed, m.width(), m.rows, m.period()),
                (feed, width, lines, period)
            );
            assert_eq!(tables::scan_ramp(m.period())[255], period as u16);
        }
        assert!(Mode::new(1440).is_err());
        assert_eq!(tables::SLOPE_SLOW[0], 0x32bb);
        assert_eq!(tables::SLOPE_FAST[0], 0x846a);
        assert_eq!(
            &tables::scan_ramp(1875)[..9],
            &[40404, 4028, 3016, 2547, 2259, 2058, 1908, 1875, 1875]
        );
    }

    #[test]
    fn matches_8300i_reference_registers() {
        // Upstream setup traces describe uncalibrated, cropped-height RGB.
        for fixture in [
            include_str!("../fixtures/1200_rgb16_setup.json"),
            include_str!("../fixtures/7200_rgb16_setup.json"),
        ] {
            let expected: serde_json::Value = serde_json::from_str(fixture).unwrap();
            let m = Mode::new(expected["meta"]["dpi"].as_u64().unwrap() as u32).unwrap();
            let mut d = scanner();
            d.init().unwrap();
            d.setup_image(m, false);
            let mut compared = 0;
            for (addr, v) in expected["registers"].as_object().unwrap() {
                let reg = u16::from_str_radix(&addr[2..], 16).unwrap();
                // Lamp, FE ports and status do not belong to the image setup.
                if matches!(
                    reg,
                    0x03 | 0x37 | 0x51 | 0x5d | 0x5e | 0x41..=0x45 | 0x48..=0x4a | 0x101 | 0x0d | 0x0f | 0x25..=0x27
                ) {
                    continue;
                }
                let mut value = u8::from_str_radix(v.as_str().unwrap(), 16).unwrap();
                if reg == REG_01 {
                    value |= REG_01_DVDSET;
                }
                assert_eq!(
                    d.asic.shadow.get(&reg),
                    Some(&value),
                    "{addr} at {} dpi",
                    m.dpi
                );
                compared += 1;
            }
            assert!(compared > 120);
        }
    }

    #[test]
    fn two_pass_scan_parks_and_switches_off_infrared() {
        let mut d = scanner();
        let m = Mode::new(600).unwrap();
        let mut previous = 0;
        let f = d
            .capture(m, true, |percent| {
                assert!(percent >= previous);
                previous = percent;
                true
            })
            .unwrap();
        assert_eq!(d.asic.usb.image_bytes, 864 * 605 * 6 * 2);
        assert_eq!((f.width, f.height), (864, 600));
        assert_eq!(f.rgb.len(), 864 * 600 * 3);
        assert_eq!(f.infrared.unwrap().len(), 864 * 600);
        assert_eq!(previous, 99);
        assert!(d.asic.usb.home);
        assert_eq!(d.asic.read(REG_IR).unwrap() & REG_IR_LED, 0);
    }

    #[test]
    fn cancellation_during_warmup_skips_the_white_strip_and_frame() {
        let mut d = scanner();
        let r = d.capture(Mode::new(600).unwrap(), false, |p| p < 2);
        assert!(matches!(r, Err(Error::Stopped)));
        assert_eq!(d.asic.usb.image_bytes, 0);
        assert!(d.asic.usb.home);
        assert_eq!(d.asic.read(REG_02).unwrap() & REG_02_MTRPWR, 0);
    }

    #[test]
    fn short_image_and_cancel_both_park() {
        for short in [false, true] {
            let mut d = scanner();
            d.asic.usb.short_read = short;
            let r = d.capture(Mode::new(600).unwrap(), true, |p| short || p < 20);
            assert!(r.is_err());
            assert_eq!(matches!(r, Err(Error::Stopped)), !short);
            assert!(d.asic.usb.home);
            if short {
                assert!(d.asic.usb.image_bytes > 0 && d.asic.usb.image_bytes < 864 * 605 * 6);
            } else {
                assert_eq!(d.asic.usb.image_bytes, 864 * 605 * 6);
            }
        }
    }

    #[test]
    fn cancelling_at_any_point_in_a_pass_drains_only_that_pass() {
        for (threshold, passes) in [(12, 1), (35, 1), (50, 1), (70, 2)] {
            let mut d = scanner();
            let mut fired = false;
            let result = d.capture(Mode::new(600).unwrap(), true, |p| {
                // A single cancellation must stick even if a later poll returns true.
                if p >= threshold && !fired {
                    fired = true;
                    return false;
                }
                true
            });
            assert!(matches!(result, Err(Error::Stopped)));
            assert_eq!(d.asic.usb.image_bytes, 864 * 605 * 6 * passes);
            assert!(d.asic.usb.home);
            assert_eq!(d.asic.read(REG_IR).unwrap() & REG_IR_LED, 0);
            assert_eq!(d.asic.read(REG_03).unwrap(), 0);
        }
    }

    #[test]
    fn stale_completion_at_home_does_not_cut_the_reference_feed_short() {
        let mut d = scanner();
        d.asic.usb.stale_probe = true;
        d.position(Mode::new(3600).unwrap()).unwrap();
        assert!(!d.asic.usb.premature_stop);
    }

    #[test]
    fn calibration_never_starts_away_from_home() {
        let mut d = scanner();
        d.asic.usb.home = false;
        assert!(d.acquire_afe_strip(false).is_err());
        assert_eq!(d.asic.usb.starts, 0);
    }

    #[test]
    fn reject_unknown_position_and_cut_power_on_feed_timeout() {
        let mut d = scanner();
        let m = Mode::new(600).unwrap();
        d.asic.usb.home = false;
        assert!(d.capture(m, false, |_| true).is_err());
        assert_eq!(d.asic.usb.starts, 0);
        d.asic.usb.home = true;
        d.asic.usb.jammed = true;
        assert!(d.capture(m, false, |_| true).is_err());
        assert_eq!(d.asic.read(REG_02).unwrap() & REG_02_MTRPWR, 0);
        assert_eq!(d.asic.usb.image_bytes, 0);
    }
}

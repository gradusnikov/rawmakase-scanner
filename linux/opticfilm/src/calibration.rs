// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Stationary strips and ASIC (hardware) shading (gl128.cpp
//! gl128_acquire_afe_strip(), gl128_acquire_shading_strip(),
//! gl128_run_asic_shading()). The ASIC applies the uploaded dark/gain table to
//! the image when 0x01 has DVDSET.

use std::time::{Duration, Instant};

use crate::device::Device;
use crate::error::{Result, bail};
use crate::regs::*;
use crate::tables::{self, PassClocks, Timing};
use crate::usb::Transport;

const STATIONARY_IDLE_WAIT: Duration = Duration::from_secs(2);
const STATIONARY_START_RETRIES: usize = 1;
const CANCEL_REG01: u8 = 0x22;

pub const SHADING_LINES: u32 = 128;
const SHADING_BLOCK_DATA_PAIRS: usize = 126;
const SHADING_BLOCK_PAD_PAIRS: usize = 2;
const SHADING_GAIN_UNITY: u32 = 0x2000;
const SHADING_GAIN_TARGET: u32 = 0xffff;

type Rgb = [u32; 3];

const REFERENCE_LIFETIME: Duration = Duration::from_secs(180);

pub struct Reference {
    dpi: u32,
    measured: Instant,
    codes: tables::FeCodes,
    dark: Vec<Rgb>,
    lamp: Reading,
}

#[derive(Clone, Copy)]
struct Reading {
    means: [f64; 3],
    black: [f64; 3],
}

#[derive(Clone, Copy, PartialEq)]
enum LampCheck {
    Cold,
    Relit,
    Validate,
}

impl Reading {
    fn matches(&self, previous: &Self) -> bool {
        (0..3).all(|c| {
            (self.means[c] - previous.means[c]).abs() < 0.02 * previous.means[c]
                && (self.black[c] - previous.black[c]).abs() <= 128.
        })
    }
}

/// Shading window: the image window at the ASIC's dpi.
#[derive(Debug, Clone, Copy)]
pub struct ShadingWindow {
    pub strpixel: u32,
    pub endpixel: u32,
    pub dpiset: u32,
    pub pixels: u32,
    pub timing: Timing,
}
impl<T: Transport> Device<T> {
    /// Abort a leftover SCAN so stationary geometry writes stick.
    fn reset_stationary_scan_engine(&mut self) -> Result<()> {
        let a = &mut self.asic;
        a.write(REG_START, 0x00)?;
        a.write(REG_01, CANCEL_REG01)?;
        a.write(REG_02, 0x00)?;
        a.write(REG_CLRCNT, CLRCNT_ALL)?;
        let deadline = a.now() + STATIONARY_IDLE_WAIT;
        while a.now() < deadline {
            let r01 = a.read(REG_01)?;
            let r02 = a.read(REG_02)?;
            let status = a.status()?;
            let idle = status.at_home() && !status.motor_enabled();
            let fixed01 = (r01 | REG_01_SHDAREA) & !REG_01_SCAN & !REG_01_DVDSET;
            if r01 & REG_01_SCAN == 0 && r02 & REG_02_MOTOR_MASK == 0 && idle {
                a.shadow.insert(REG_01, r01);
                a.shadow.insert(REG_02, r02);
                if r01 & REG_01_DVDSET != 0 {
                    a.write(REG_01, fixed01)?;
                }
                return Ok(());
            }
            if r01 & REG_01_SCAN != 0 {
                a.write(REG_01, fixed01)?;
            }
            if r02 & REG_02_MOTOR_MASK != 0 {
                a.write(REG_02, 0x00)?;
            }
            a.sleep(Duration::from_millis(20));
        }
        bail!("Scanner did not become idle at home before calibration. Power-cycle the scanner.")
    }

    fn setup_afe_strip_regs(&mut self, wide: bool) -> Result<()> {
        self.write_sensor_regs(false)?;
        let a = &mut self.asic;
        a.write(REG_DUMMY, if self.pre_offset { 2 } else { 0x17 })?;
        a.write(REG_CLK_A, tables::AFE_CLOCKS.clk_a)?;
        a.write(REG_CLK_B, tables::AFE_CLOCKS.clk_b)?;
        a.write(REG_GPO_A3, 0)?;
        for (reg, v) in [(0xa6, 0), (0xa7, 1), (0xa8, 0), (0xa9, 1)] {
            a.write(reg, v)?;
        }

        let end = if wide {
            tables::AFE_WIDE_ENDPIXEL
        } else {
            tables::AFE_ENDPIXEL
        };
        a.shadow_set24(REG_LINCNT, 1);
        a.shadow_set16(REG_DPISET, tables::AFE_DPISET);
        a.shadow_set24(REG_STRPIXEL, tables::AFE_STRPIXEL);
        a.shadow_set24(REG_ENDPIXEL, end);
        a.shadow_set24(REG_FEEDL, 1);
        a.shadow_set24(
            REG_LPERIOD,
            10851
                + (if self.pre_offset { 512 } else { 10378 }) / (if self.high_dpi { 2 } else { 4 }),
        );
        a.shadow_set24(REG_EXPOSURE, tables::EXPOSURE);
        a.write(REG_DEPTH_A, DEPTH16_A)?;
        a.write(REG_DEPTH_B, DEPTH16_B)?;

        // No motor.
        a.set(REG_02, 0x00)?;
        let r01 = (a.shadow_get(REG_01) | REG_01_SHDAREA) & !REG_01_SCAN & !REG_01_DVDSET;
        a.set(REG_01, r01)?;

        for (base, len) in [
            (REG_LINCNT, 3),
            (REG_DPISET, 2),
            (REG_STRPIXEL, 3),
            (REG_ENDPIXEL, 3),
            (REG_FEEDL, 3),
            (REG_LPERIOD, 3),
            (REG_EXPOSURE, 3),
        ] {
            for addr in base..base + len {
                let value = a.shadow_get(addr);
                a.write(addr, value)?;
            }
        }
        Ok(())
    }

    /// Start sequence: motor off, CLRCNT, 0x01 from the
    /// shadow (a read-modify-write can pick up SCAN/DVDSET left by the
    /// previous image pass, and then START never fills the buffer), START.
    fn start_stationary_strip(&mut self) -> Result<()> {
        let a = &mut self.asic;
        a.write(REG_02, 0x00)?;
        if a.read(REG_02)? & REG_02_MOTOR_MASK != 0 {
            a.write(REG_02, 0x00)?;
        }
        a.write(REG_CLRCNT, CLRCNT_ALL)?;
        let r01 = (a.shadow_get(REG_01) | REG_01_SHDAREA | REG_01_SCAN) & !REG_01_DVDSET;
        a.set(REG_01, r01)?;
        a.write(REG_START, START_GO)
    }

    /// Poll until strip data is ready. Stationary: HOME and not BUFEMPTY, or a
    /// known ready code. Motorized (white strip): any not-BUFEMPTY.
    fn wait_strip_data(&mut self, timeout: Duration, motorized: bool) -> Result<()> {
        let a = &mut self.asic;
        a.status()?;
        let deadline = a.now() + timeout;
        let mut last = 0xff;
        while a.now() < deadline {
            let status = a.status()?;
            last = a.read(REG_STATUS)?;
            let ready = if motorized {
                !status.buffer_empty()
            } else {
                Status(last).is_stationary_ready_code()
                    || (!status.buffer_empty() && status.at_home())
            };
            if ready {
                return Ok(());
            }
            a.sleep(Duration::from_millis(10));
        }
        let kind = if motorized { "motorized" } else { "stationary" };
        bail!("no {kind} strip data within {timeout:?} (last status {last:#04x})")
    }

    /// One stationary 16-bit AFE strip. Does not move the carriage.
    pub fn acquire_afe_strip(&mut self, wide: bool) -> Result<Vec<u8>> {
        let pixels = afe_strip_pixels(wide);
        self.reset_stationary_scan_engine()?;
        self.setup_afe_strip_regs(wide)?;

        let mut started = Err(crate::error::Error::Device("AFE strip start failed".into()));
        for attempt in 0..=STATIONARY_START_RETRIES {
            if attempt > 0 {
                self.reset_stationary_scan_engine()?;
            }
            self.start_stationary_strip()?;
            started = self.wait_strip_data(Duration::from_secs(5), false);
            if started.is_ok() {
                break;
            }
            self.reset_stationary_scan_engine()?;
        }
        started?;

        let data = self.asic.bulk_read(pixels as usize * 6)?;
        let r01 = self.asic.shadow_get(REG_01) & !REG_01_SCAN;
        self.asic.set(REG_01, r01)?;
        Ok(data)
    }

    /// Dark strip: stationary, lamp off. White strip: DVDSET, motor powered.
    fn acquire_shading_strip(&mut self, w: &ShadingWindow, white: bool) -> Result<Vec<u8>> {
        let clocks: PassClocks = if white { w.timing.white } else { w.timing.dark };
        if !white {
            self.reset_stationary_scan_engine()?;
        }
        let a = &mut self.asic;
        a.write(REG_DUMMY, clocks.dummy)?;
        a.write(REG_CLK_A, clocks.clk_a)?;
        a.write(REG_CLK_B, clocks.clk_b)?;
        a.write(0x1d, 0x80 | tables::Mode::new(w.dpiset * 6)?.strip_linesel)?;
        for (reg, v) in [(0xa6, 0), (0xa7, 1), (0xa8, 0), (0xa9, 1)] {
            a.write(reg, v)?;
        }
        a.write24(REG_LINCNT, SHADING_LINES)?;
        a.write(REG_DPISET, (w.dpiset >> 8) as u8)?;
        a.write(REG_DPISET + 1, w.dpiset as u8)?;
        a.write24(REG_STRPIXEL, w.strpixel)?;
        a.write24(REG_ENDPIXEL, w.endpixel)?;
        a.write24(REG_FEEDL, 1)?;
        a.write24(REG_LPERIOD, w.timing.lperiod)?;
        a.write24(REG_EXPOSURE, tables::EXPOSURE)?;
        a.write(REG_DEPTH_A, DEPTH16_A)?;
        a.write(REG_DEPTH_B, DEPTH16_B)?;

        let mut r01 = if white {
            a.write(REG_02, REG_02_MTRPWR | REG_02_AGOHOME)?;
            a.write(0x3b, 0x00)?;
            a.write(REG_GPO_A3, 0x00)?;
            (0x22 | REG_01_SHDAREA | REG_01_DVDSET) & !REG_01_SCAN
        } else {
            a.write(REG_02, 0x00)?;
            a.write(REG_GPO_A3, 0x01)?;
            (0x22 | REG_01_SHDAREA) & !REG_01_SCAN & !REG_01_DVDSET
        };
        a.write(REG_01, r01)?;
        a.write(REG_CLRCNT, CLRCNT_ALL)?;
        r01 |= REG_01_SCAN;
        a.write(REG_01, r01)?;
        let result = (|| {
            self.asic.write(REG_START, START_GO)?;
            self.wait_strip_data(Duration::from_secs(30), white)?;
            self.asic
                .bulk_read(w.pixels as usize * SHADING_LINES as usize * 6)
        })();
        // Clear SCAN on a failed transfer as well. Unlike a normal feed,
        // the white reference arms AGOHOME before it ever moves.
        self.asic.write(REG_01, r01 & !REG_01_SCAN)?;
        if white {
            self.wait_home()?;
        }
        self.asic.write(REG_02, 0)?;
        result
    }

    pub fn upload_ramp(&mut self, period: u32) -> Result<()> {
        let bytes = le_bytes(&tables::scan_ramp(period));
        for addr in AHB_CHANNELS {
            self.asic.write_ahb(addr, &bytes)?;
        }
        Ok(())
    }

    pub fn upload_calibration_tables(&mut self) -> Result<()> {
        self.upload_slope(tables::SLOPE_FAST)?;
        self.upload_ramp(tables::EXPOSURE)
    }
    /// Motor slope table to both slope slots.
    pub fn upload_slope(&mut self, slope: &[u16]) -> Result<()> {
        let bytes = le_bytes(slope);
        self.asic.write_ahb(AHB_SLOPE_SCAN, &bytes)?;
        self.asic.write_ahb(AHB_SLOPE_FAST, &bytes)
    }

    #[cfg(test)]
    pub fn calibrate(
        &mut self,
        mode: tables::Mode,
        ir: bool,
        progress: &mut impl FnMut(u32) -> bool,
    ) -> Result<Option<Vec<u32>>> {
        self.calibrate_for(mode, ir, [1.; 3], progress)
    }

    pub fn calibrate_for(
        &mut self,
        mode: tables::Mode,
        ir: bool,
        boost: [f32; 3],
        progress: &mut impl FnMut(u32) -> bool,
    ) -> Result<Option<Vec<u32>>> {
        let w = ShadingWindow {
            strpixel: tables::FIRST,
            endpixel: tables::END,
            dpiset: mode.dpi / 6,
            pixels: mode.width(),
            timing: mode.timing,
        };
        self.write_sensor_regs(true)?;
        self.high_dpi = mode.dpi >= 3600;
        if ir {
            self.light = crate::device::Light::Infrared;
            self.lamp_on()?;
            self.asic.sleep(Duration::from_millis(300));
        } else {
            self.light = crate::device::Light::White;
            self.lamp_boot_sequence()?;
            self.lamp_on()?;
            if self.lamp_warmup_pending {
                self.set_fe_codes(tables::SHADING_GAINS, tables::LAMP_OFFSETS)?;
                self.wait_for_lamp(LampCheck::Cold, || progress(2))?;
                self.lamp_warmup_pending = false;
            }
        }
        crate::check(progress(4))?;
        let n = w.pixels as usize;
        let mut reference = None;
        let ir_dark;
        let (codes, dark) = if ir {
            let codes = self.search_frontend(true)?;
            crate::check(progress(6))?;
            ir_dark = vec![[0; 3]; n];
            (codes, &ir_dark)
        } else {
            let r = reference.insert(self.rgb_reference(&w, progress)?);
            (r.codes, &r.dark)
        };
        // Probe optical black at the actual imaging gain. Keep the lamp
        // reference at normal gain, where it has headroom, and cache only
        // the normal calibration for subsequent frames.
        let raised = crate::merge::gain_codes(codes.0, boost);
        let adjusted = if !ir && raised != codes.0 {
            self.pre_offset = false;
            let offsets = self
                .black_offsets(raised, 1280., [15, 23, 19])?
                .map(encode_offset);
            crate::check(progress(7))?;
            self.lamp_off()?;
            self.asic.sleep(Duration::from_millis(340));
            let black = self.dark_reference(&w, (raised, offsets))?;
            self.set_fe_codes(codes.0, codes.1)?;
            self.lamp_on()?;
            self.wait_for_lamp(LampCheck::Relit, || progress(7))?;
            Some((offsets, black))
        } else {
            None
        };
        self.reset_stationary_scan_engine()?;
        let declared = declared_shading_size(w.pixels);
        let unity = pack_shading_table(dark, &vec![[SHADING_GAIN_UNITY; 3]; n], declared)?;
        self.asic.write_ahb(AHB_SHADING, &unity)?;
        self.set_fe_codes(codes.0, codes.1)?;
        self.upload_ramp(tables::EXPOSURE * (1 + u32::from(mode.strip_linesel)) / 4)?;
        crate::check(progress(8))?;
        self.require_home()?;
        let white_raw = self.acquire_shading_strip(&w, true)?;
        let white = average_columns(&white_raw, w.pixels, SHADING_LINES);
        self.asic.write(REG_DEPTH_A, 0x17)?;
        self.asic.write(REG_DEPTH_A, 0x1f)?;
        if ir {
            let illumination: Vec<_> = white.iter().map(|p| (p[0] + p[1] + p[2] + 1) / 3).collect();
            check_infrared_white(&illumination)?;
            return Ok(Some(illumination));
        }
        for c in 0..3 {
            if white
                .iter()
                .filter(|v| (10000..65500).contains(&v[c]))
                .count()
                < n / 2
            {
                bail!("Unusable white reference on channel {c}. Check the lamp and film holder.")
            }
        }
        let dark = if let Some((offsets, black)) = &adjusted {
            self.set_fe_codes(raised, *offsets)?;
            black
        } else {
            dark
        };
        let measured = pack_shading_table(dark, &shading_gains(&white, 1.0), declared)?;
        self.asic.write_ahb(AHB_SHADING, &measured)?;
        self.references.extend(reference);
        Ok(None)
    }

    fn rgb_reference(
        &mut self,
        w: &ShadingWindow,
        progress: &mut impl FnMut(u32) -> bool,
    ) -> Result<Reference> {
        let dpi = w.dpiset * 6;
        let now = self.asic.now();
        self.references
            .retain(|r| now.duration_since(r.measured) < REFERENCE_LIFETIME);
        if let Some(index) = self.references.iter().position(|r| r.dpi == dpi) {
            let reference = self.references.swap_remove(index);
            self.pre_offset = false;
            self.set_fe_codes(reference.codes.0, reference.codes.1)?;
            let current = self.wait_for_lamp(LampCheck::Validate, || progress(4))?;
            if current.is_some_and(|reading| reading.matches(&reference.lamp)) {
                self.asic
                    .trace
                    .op(format_args!("RGB reference reused {dpi}"));
                return Ok(reference);
            }
            self.asic
                .trace
                .op(format_args!("RGB reference drift {dpi}"));
        }
        let codes = self.search_frontend(false)?;
        crate::check(progress(6))?;
        self.lamp_off()?;
        self.asic.sleep(Duration::from_millis(340));
        let dark = self.dark_reference(w, codes)?;
        self.lamp_on()?;
        let Some(lamp) = self.wait_for_lamp(LampCheck::Relit, || progress(7))? else {
            bail!("The scanner lamp did not stabilize.")
        };
        Ok(Reference {
            dpi,
            measured: self.asic.now(),
            codes,
            dark,
            lamp,
        })
    }

    // A cached setting gets one short validation window. If it is unstable,
    // return None to start over with fresh gains rather than time out on it.
    fn wait_for_lamp(
        &mut self,
        check: LampCheck,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<Reading>> {
        let cold = check == LampCheck::Cold;
        let deadline = self.asic.now() + Duration::from_secs(if cold { 60 } else { 20 });
        let mut window = [[0.; 3]; 4];
        let mut samples = 0;
        loop {
            crate::check(keep_going())?;
            let delay = if cold {
                1000
            } else if samples == 0 {
                400
            } else {
                200
            };
            self.asic.sleep(Duration::from_millis(delay));
            if self.asic.now() > deadline {
                bail!("The scanner lamp did not stabilize.")
            }
            let strip = self.acquire_afe_strip(false)?;
            let means = channel_means_chunky(&strip, afe_strip_pixels(false));
            let black = optical_black_means(&strip);
            self.asic
                .trace
                .op(format_args!("Lamp RGB {means:.0?} black {black:.0?}"));
            window[samples % window.len()] = means;
            samples += 1;
            if samples >= window.len() {
                if stable_lamp(&window) {
                    return Ok(Some(Reading { means, black }));
                }
                if check == LampCheck::Validate {
                    return Ok(None);
                }
            }
        }
    }
    /// Second lamp pulse train, once per boot, before the first strip.
    fn lamp_boot_sequence(&mut self) -> Result<()> {
        if self.lamp_boot_sequence_pending {
            self.asic.write(REG_03, REG_03_XPASEL)?;
            self.asic.write(REG_DEPTH_A, DEPTH16_A)?;
            self.set_fe_initial()?;
            self.asic.sleep(Duration::from_millis(190));
            self.asic.write(REG_03, 0x00)?;
            self.asic.sleep(Duration::from_micros(2300));
            self.lamp_pulses(&[0x20, 0x20, 0x30, 0x20, 0x30])?;
            self.lamp_boot_sequence_pending = false;
        }
        Ok(())
    }

    /// Lamp-off dark strip with the given front end codes, averaged per column parity.
    fn dark_reference(
        &mut self,
        w: &ShadingWindow,
        codes: ([u16; 3], [u16; 3]),
    ) -> Result<Vec<Rgb>> {
        self.set_fe_codes(codes.0, codes.1)?;
        let raw = self.acquire_shading_strip(w, false)?;
        let dark = parity_dark(&average_columns(&raw, w.pixels, SHADING_LINES));
        log::info!(
            "dark {codes:?}: even={:?} odd={:?}",
            dark[0],
            dark[dark.len().min(2) - 1]
        );
        Ok(dark)
    }
    fn search_frontend(&mut self, ir: bool) -> Result<tables::FeCodes> {
        let (targets, black, fallback) = if ir {
            (
                tables::IR_WHITE_TARGETS,
                tables::IR_BLACK_TARGET,
                tables::IR_FALLBACK_OFFSETS,
            )
        } else {
            ([50518., 55518., 56428.], 1280., [15, 23, 19])
        };
        self.pre_offset = true;
        let zero = [0; 3];
        // The first strip after the sensor sat idle reads high black: discard it.
        self.set_fe_codes(zero, [tables::AFE_OFFSET_PROBE[0]; 3])?;
        self.acquire_afe_strip(false)?;
        let pre = self.black_offsets(
            zero,
            tables::IR_PRE_OFFSET_BLACK,
            tables::IR_FALLBACK_PRE_OFFSETS,
        )?;
        self.pre_offset = false;
        self.set_fe_codes(zero, pre.map(encode_offset))?;
        let means = channel_means_chunky(&self.acquire_afe_strip(true)?, afe_strip_pixels(true));
        let gains = [0, 1, 2].map(|c| gain_code(means[c], targets[c]));
        let offsets = self.black_offsets(gains, black, fallback)?;
        log::info!(
            "front end: pre-offsets {pre:?}, wide means {means:.0?}, gains {gains:?}, offsets {offsets:?}"
        );
        let offsets = offsets.map(encode_offset);
        self.set_fe_codes(gains, offsets)?;
        Ok((gains, offsets))
    }

    /// Signed offsets that put optical black at `target` under `gains`, from
    /// narrow strips at the two probe offsets; `fallback` per channel when the
    /// probe barely moves it.
    fn black_offsets(
        &mut self,
        gains: [u16; 3],
        target: f64,
        fallback: [i32; 3],
    ) -> Result<[i32; 3]> {
        let [low, high] = tables::AFE_OFFSET_PROBE;
        let mut black = [[0.0; 3]; 2];
        for (k, code) in [low, high].into_iter().enumerate() {
            self.set_fe_codes(gains, [code; 3])?;
            black[k] = optical_black_means(&self.acquire_afe_strip(false)?);
        }
        Ok(std::array::from_fn(|c| {
            let per_code = (black[1][c] - black[0][c]) / f64::from(high - low);
            if per_code < tables::AFE_MIN_COUNTS_PER_OFFSET {
                log::warn!(
                    "offset probe: channel {c} black {:.0} -> {:.0}, using {}",
                    black[0][c],
                    black[1][c],
                    fallback[c]
                );
                return fallback[c];
            }
            let value = f64::from(low) + (target - black[0][c]) / per_code;
            (value.round() as i32).clamp(-tables::AFE_OFFSET_MAX, tables::AFE_OFFSET_MAX)
        }))
    }
}

// Check the whole interval so gradual drift cannot pass as three small steps.
fn stable_lamp(samples: &[[f64; 3]; 4]) -> bool {
    samples
        .iter()
        .all(|s| s.iter().copied().fold(0., f64::max) > 10000.)
        && (0..3).all(|c| {
            let min = samples.iter().map(|s| s[c]).fold(f64::INFINITY, f64::min);
            let max = samples.iter().map(|s| s[c]).fold(0., f64::max);
            max - min < 0.02 * min
        })
}

/// Rejects a white strip too dim, mostly clipped, or with dropped columns.
fn check_infrared_white(white: &[u32]) -> Result<()> {
    let n = white.len().max(1) as f64;
    let mean = white.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let clipped = white
        .iter()
        .filter(|&&v| v > tables::IR_WHITE_CLIP_LEVEL)
        .count() as f64;
    let zero = white.iter().filter(|&&v| v == 0).count();
    log::info!(
        "infrared white strip mean={mean:.0} min={:?} max={:?}",
        white.iter().min(),
        white.iter().max()
    );
    if mean < tables::IR_WHITE_MEAN_MIN {
        bail!("infrared white strip too dim (mean {mean:.0})");
    }
    if clipped >= tables::IR_WHITE_CLIP_FRACTION * n {
        bail!(
            "infrared white strip clipped ({clipped} of {} columns)",
            white.len()
        );
    }
    if zero > (white.len() / 20).max(8) {
        bail!("infrared white strip has {zero} empty columns");
    }
    Ok(())
}

/// PGA gain code that brings a level read at gain 0 to `target`: the inverse
/// of the front end's gain law, gain = 6 / (6 - 5 * code / 63).
fn gain_code(mean: f64, target: f64) -> u16 {
    (75.6 - 75.6 * mean / target)
        .floor()
        .clamp(0.0, f64::from(tables::AFE_GAIN_MAX)) as u16
}

/// Signed offset to the 9-bit sign-magnitude front end code.
fn encode_offset(value: i32) -> u16 {
    let v = value.clamp(-tables::AFE_OFFSET_MAX, tables::AFE_OFFSET_MAX);
    if v < 0 { 0x100 | (-v) as u16 } else { v as u16 }
}

/// Mean R/G/B of a chunky 16-bit strip (RGBRGB...).
fn channel_means_chunky(strip: &[u8], pixels: u32) -> [f64; 3] {
    let n = (pixels as usize).min(strip.len() / 6).max(1);
    [0, 1, 2].map(|c| {
        (0..n)
            .map(|x| f64::from(u16_at(strip, x * 6 + c * 2)))
            .sum::<f64>()
            / n as f64
    })
}

/// Mean R/G/B of the optical-black columns of a narrow AFE strip.
fn optical_black_means(strip: &[u8]) -> [f64; 3] {
    let cols = tables::AFE_OPTICAL_BLACK;
    let n = cols.len() as f64;
    [0, 1, 2].map(|c| {
        cols.clone()
            .map(|x| f64::from(u16_at(strip, x * 6 + c * 2)))
            .sum::<f64>()
            / n
    })
}

pub fn afe_strip_pixels(wide: bool) -> u32 {
    let end = if wide {
        tables::AFE_WIDE_ENDPIXEL
    } else {
        tables::AFE_ENDPIXEL
    };
    end - tables::AFE_STRPIXEL
}

fn le_bytes(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn u16_at(data: &[u8], offset: usize) -> u32 {
    u32::from(u16::from_le_bytes([data[offset], data[offset + 1]]))
}

/// Column means of chunky 16-bit RGB strip data.
fn average_columns(raw: &[u8], pixels: u32, lines: u32) -> Vec<Rgb> {
    let row = pixels as usize * 6;
    (0..pixels as usize)
        .map(|x| {
            [0, 1, 2].map(|c| {
                let sum: f64 = (0..lines as usize)
                    .map(|y| f64::from(u16_at(raw, y * row + x * 6 + c * 2)))
                    .sum();
                (sum / f64::from(lines)).round() as u32
            })
        })
        .collect()
}

/// Dark level per column parity: the CCD's two staggered rows have their own
/// dark level, and a single mean leaves stripes in the shadows at 1440/2400/7200.
fn parity_dark(dark: &[Rgb]) -> Vec<Rgb> {
    let mut acc = [[0.0f64; 3]; 2];
    let mut n = [0usize; 2];
    for (x, px) in dark.iter().enumerate() {
        for c in 0..3 {
            acc[x % 2][c] += f64::from(px[c]);
        }
        n[x % 2] += 1;
    }
    let mean = [0, 1].map(|p| {
        let q = if n[p] > 0 { p } else { 1 - p };
        acc[q].map(|s| (s / n[q].max(1) as f64).round() as u32)
    });
    (0..dark.len()).map(|x| mean[x % 2]).collect()
}

/// Gain per column and channel that maps `white * exposure` to full scale.
fn shading_gains(white: &[Rgb], exposure: f64) -> Vec<Rgb> {
    white
        .iter()
        .map(|px| {
            px.map(|w| {
                let level = (f64::from(w) * exposure).max(1.0);
                let gain = (f64::from(SHADING_GAIN_TARGET) * f64::from(SHADING_GAIN_UNITY) / level)
                    .round();
                (gain as u32).clamp(SHADING_GAIN_UNITY / 4, SHADING_GAIN_UNITY * 4)
            })
        })
        .collect()
}

fn declared_shading_size(entries: u32) -> usize {
    let data = entries as usize * 3;
    4 * (data + SHADING_BLOCK_PAD_PAIRS * (data / SHADING_BLOCK_DATA_PAIRS))
}

/// (dark, gain) u16 LE pairs per pixel and channel, two (last dark, 0) pad
/// pairs after every 126 data pairs, zero-filled tail.
fn pack_shading_table(dark: &[Rgb], gain: &[Rgb], declared: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(declared);
    let mut pairs = 0usize;
    let mut last_dark = 0u16;
    for (d, g) in dark.iter().zip(gain) {
        for c in 0..3 {
            if pairs > 0 && pairs.is_multiple_of(SHADING_BLOCK_DATA_PAIRS) {
                for _ in 0..SHADING_BLOCK_PAD_PAIRS {
                    out.extend_from_slice(&last_dark.to_le_bytes());
                    out.extend_from_slice(&0u16.to_le_bytes());
                }
            }
            last_dark = d[c] as u16;
            out.extend_from_slice(&last_dark.to_le_bytes());
            out.extend_from_slice(&(g[c] as u16).to_le_bytes());
            pairs += 1;
        }
    }
    if out.len() > declared {
        bail!(
            "shading payload {} exceeds declared size {declared}",
            out.len()
        );
    }
    out.resize(declared, 0);
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimTransport;

    #[test]
    fn lamp_check_rejects_dim_and_slowly_drifting_channels() {
        assert!(!stable_lamp(&[[9999.; 3]; 4]));
        let mut window = [[30000., 40000., 50000.]; 4];
        assert!(stable_lamp(&window));
        for (i, sample) in window.iter_mut().enumerate() {
            sample[0] += 300. * i as f64;
        }
        assert!(!stable_lamp(&window));
    }

    #[test]
    fn dim_lamp_rejects_reuse_quickly_and_times_out_on_recalibration() {
        let mut d = Device::new(SimTransport::default());
        d.init().unwrap();
        d.asic.usb.strip_byte = 0;
        let start = d.asic.now();
        assert!(
            d.wait_for_lamp(LampCheck::Validate, || true)
                .unwrap()
                .is_none()
        );
        assert_eq!(d.asic.now() - start, Duration::from_secs(1));
        let start = d.asic.now();
        assert!(matches!(
            d.wait_for_lamp(LampCheck::Relit, || true),
            Err(crate::Error::Device(_))
        ));
        assert!(d.asic.now() - start >= Duration::from_secs(20));
        assert!(d.asic.usb.home);
    }

    #[test]
    fn film_gain_does_not_change_the_cached_reference() {
        let mut d = Device::new(SimTransport::default());
        let mode = tables::Mode::new(1200).unwrap();
        d.init().unwrap();
        d.calibrate(mode, false, &mut |_| true).unwrap();
        let normal = d.references[0].codes;
        let dark = d.references[0].dark.clone();
        let boost = [1., 1.5, 2.];
        d.init().unwrap();
        d.calibrate_for(mode, false, boost, &mut |_| true).unwrap();
        assert_eq!(d.frontend[2..5], crate::merge::gain_codes(normal.0, boost));
        assert_ne!(d.frontend[2..5], normal.0);
        assert_eq!(d.references[0].codes, normal);
        assert_eq!(d.references[0].dark, dark);
        d.init().unwrap();
        d.calibrate(mode, false, &mut |_| true).unwrap();
        assert_eq!(d.frontend[2..5], normal.0);
        assert!(d.asic.usb.home);
    }

    #[test]
    fn cold_start_still_takes_four_seconds_and_invalidates_references() {
        let mut d = Device::new(SimTransport::default());
        let mode = tables::Mode::new(600).unwrap();
        d.init().unwrap();
        d.calibrate(mode, false, &mut |_| true).unwrap();
        assert_eq!(d.references.len(), 1);
        d.asic.write(0x06, 0).unwrap();
        d.init().unwrap();
        assert!(d.references.is_empty());
        let start = d.asic.now();
        let mut samples = 0;
        let result = d.calibrate(mode, false, &mut |p| {
            samples += usize::from(p == 2);
            p < 4
        });
        assert!(matches!(result, Err(crate::Error::Stopped)));
        assert_eq!(samples, 4);
        assert!(d.asic.now() - start >= Duration::from_secs(4));
    }

    #[test]
    fn reuse_checks_black_and_rgb_and_does_not_extend_expiry() {
        let mut d = Device::new(SimTransport::default());
        let run = |d: &mut Device<SimTransport>, dpi, ir| {
            d.init().unwrap();
            let mut fresh = false;
            d.calibrate(tables::Mode::new(dpi).unwrap(), ir, &mut |p| {
                fresh |= p == 6;
                true
            })
            .unwrap();
            fresh
        };
        assert!(run(&mut d, 600, false));
        let first = d.references[0].measured;
        assert!(run(&mut d, 1200, false));
        assert!(run(&mut d, 600, true));
        assert!(!run(&mut d, 600, false));
        assert_eq!(d.references.len(), 2);
        assert_eq!(d.references.last().unwrap().measured, first);
        d.references.last_mut().unwrap().lamp.black[1] += 129.;
        assert!(run(&mut d, 600, false));
        d.references.last_mut().unwrap().lamp.means[2] *= 1.03;
        assert!(run(&mut d, 600, false));
        d.asic.sleep(REFERENCE_LIFETIME);
        assert!(run(&mut d, 600, false));
        assert_eq!(d.references.len(), 1);
    }

    #[test]
    fn cancelling_validation_skips_new_reference_and_image() {
        let mut d = Device::new(SimTransport::default());
        let mode = tables::Mode::new(600).unwrap();
        d.init().unwrap();
        d.calibrate(mode, false, &mut |_| true).unwrap();
        d.init().unwrap();
        let mut polls = 0;
        let result = d.calibrate(mode, false, &mut |_| {
            polls += 1;
            polls < 3
        });
        assert!(matches!(result, Err(crate::Error::Stopped)));
        assert!(d.references.is_empty());
        assert!(d.asic.usb.home);
        assert_eq!(d.asic.usb.image_bytes, 0);
    }

    #[test]
    fn shading_size_matches_sane_1200_strip() {
        assert_eq!(declared_shading_size(1724), 21016);
    }

    #[test]
    fn front_end_codes() {
        assert_eq!(encode_offset(-31), 0x11f);
        assert_eq!(encode_offset(15), 15);
        assert_eq!(encode_offset(-400), 0x1ff);
        // The gain law: a level at the target needs no gain, half of it ~2x.
        assert_eq!(gain_code(52313.0, 52313.0), 0);
        assert_eq!(gain_code(26000.0, 52313.0), 38);
        assert_eq!(gain_code(1.0, 52313.0), 63);
    }
}

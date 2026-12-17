// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Full frame only. Measured values from pyopticfilm GL128 comparison §10.
pub use crate::registers::*;
/// Dummy pixel count and pixel clocks (0x2b, 0xa5, 0xab) of one pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassClocks {
    pub dummy: u8,
    pub clk_a: u8,
    pub clk_b: u8,
}

/// Line timing of one scan: LPERIOD shared by the dark, white and image passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub lperiod: u32,
    pub image: PassClocks,
    pub dark: PassClocks,
    pub white: PassClocks,
}

const fn clocks(dummy: u8, clk_a: u8, clk_b: u8) -> PassClocks {
    PassClocks {
        dummy,
        clk_a,
        clk_b,
    }
}

/// Stationary AFE strips: window in native pixels, DPISET, clocks and line period.
pub const AFE_STRPIXEL: u32 = 0x40;
pub const AFE_ENDPIXEL: u32 = 0x240;
pub const AFE_WIDE_ENDPIXEL: u32 = 0x40 + 62268 / 6;
pub const AFE_DPISET: u32 = 1200;
pub const AFE_CLOCKS: PassClocks = clocks(0x04, 0x01, 0x30);

/// EXPOSURE (0x7d-0x7f) of standard passes and of the calibration exposure tables.
pub const EXPOSURE: u32 = 15000;
/// Front end codes per channel: PGA gains (front end registers 2-4) and
/// offsets (5-7, 9-bit sign-magnitude: bit 8 negates).
pub type FeCodes = ([u16; 3], [u16; 3]);

/// Gains of the dark, white and lamp strips.
pub const SHADING_GAINS: [u16; 3] = [39, 32, 39];
/// Offsets of the lamp warm-up, relight and white strips.
pub const LAMP_OFFSETS: [u16; 3] = [56, 69, 61];

// --- Infrared pass (pyopticfilm scan/calib_gl128.py) ------------------------------

/// Largest PGA gain code (6 bits) and offset magnitude (8 bits plus sign).
pub const AFE_GAIN_MAX: u16 = 0x3f;
pub const AFE_OFFSET_MAX: i32 = 0xff;
/// Offset codes of the two-point optical-black probe.
pub const AFE_OFFSET_PROBE: [u16; 2] = [0x80, 0xff];
/// Below this many counts per offset step a probe is unusable and the
/// fallback codes stand in for that channel.
pub const AFE_MIN_COUNTS_PER_OFFSET: f64 = 4.0;
/// Shielded columns of the narrow AFE strip used as optical black (of 0-59).
pub const AFE_OPTICAL_BLACK: std::ops::Range<usize> = 2..56;
/// Optical black for the gain measurement (gains 0), and under the IR gains.
pub const IR_PRE_OFFSET_BLACK: f64 = 48.0;
pub const IR_BLACK_TARGET: f64 = 0.0;
/// Wide-strip level per channel that the IR gains aim for.
pub const IR_WHITE_TARGETS: [f64; 3] = [52313.0, 52639.0, 52515.0];
pub const IR_FALLBACK_PRE_OFFSETS: [i32; 3] = [-95, -82, -81];
pub const IR_FALLBACK_OFFSETS: [i32; 3] = [-31, -20, -28];
/// An IR white strip is usable with a mean of at least this, and fewer than
/// IR_WHITE_CLIP_FRACTION of its samples above IR_WHITE_CLIP_LEVEL.
pub const IR_WHITE_MEAN_MIN: f64 = 10000.0;
pub const IR_WHITE_CLIP_LEVEL: u32 = 60000;
pub const IR_WHITE_CLIP_FRACTION: f64 = 0.9;

/// Front end boot values (registers 0x00-0x07).
pub const FE_INITIAL: [u16; 8] = [0x00f8, 0x0080, 0, 0, 0, 0, 0, 0];

/// Only measured full-frame modes. The horizontal window and the line
/// count include the extra rows needed for the staggered CCD channels.
pub const RESOLUTIONS: [u32; 5] = [600, 1200, 2400, 3600, 7200];
pub const FIRST: u32 = 242;
pub const END: u32 = 10610;
pub const REFERENCE_STEPS: u32 = 28292;

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub dpi: u32,
    pub feed: u32,
    pub exposure: u32,
    pub rows: u32,
    pub timing: Timing,
    pub strip_linesel: u8,
    pub stagger: f32,
}

impl Mode {
    pub fn new(dpi: u32) -> crate::Result<Self> {
        // feed, LINCNT, LPERIOD, image dummy/clock, dark dummy, white dummy/clock,
        // shading LINESEL and even-column correction in CCD rows.
        let (feed, rows, lperiod, dummy, clock, dark, white, wclk, strip_linesel, stagger) =
            match dpi {
                600 => (13040, 605, 11067, 6, 0x59, 2, 3, 3, 0, 0.),
                1200 => (13112, 1209, 11283, 7, 0x12, 4, 6, 3, 0, 0.),
                2400 => (13124, 2417, 11715, 11, 5, 8, 11, 2, 1, 1.15),
                3600 => (13126, 3625, 13443, 16, 3, 12, 16, 2, 1, 0.),
                7200 => (13128, 7253, 16035, 31, 2, 23, 38, 2, 3, 4.),
                _ => {
                    return Err(crate::Error::InvalidRequest(format!(
                        "Unsupported 8300i resolution: {dpi} dpi"
                    )));
                }
            };
        let timing = Timing {
            lperiod,
            image: clocks(dummy, clock, clock),
            dark: clocks(dark, 1, 0x30),
            white: clocks(white, wclk, wclk),
        };
        let mode = Self {
            exposure: EXPOSURE,
            dpi,
            feed,
            rows,
            timing,
            strip_linesel,
            stagger,
        };
        mode.checked()
    }

    // Only the two full-frame long passes measured on this model
    // (pyopticfilm GL128 comparison §10.3). Leave strip clocks alone.
    pub fn long(mut self) -> crate::Result<Self> {
        if !matches!(self.dpi, 1200 | 3600) {
            return Err(crate::Error::InvalidRequest(
                "Archive requires 1200 or 3600 dpi".into(),
            ));
        }
        self.exposure = 60000;
        self.feed = 13128;
        self.timing.image = clocks(self.timing.image.dummy, 2, 2);
        self.checked()
    }

    fn checked(self) -> crate::Result<Self> {
        let Self {
            feed, rows, dpi, ..
        } = self;
        // No arbitrary offsets, extrapolated line counts or oversized moves.
        if feed > 13128 || feed + (rows * 14400u32).div_ceil(dpi) > 27648 {
            return Err(crate::Error::InvalidRequest(
                "Outside 8300i travel envelope".into(),
            ));
        }
        Ok(self)
    }

    pub fn width(self) -> u32 {
        (END - FIRST) * self.dpi / 7200
    }
    pub fn linesel(self) -> u8 {
        u8::from(self.dpi == 7200)
    }
    pub fn period(self) -> u32 {
        self.exposure * (1 + u32::from(self.linesel())) * self.dpi / 14400
    }
}

/// 8300i scan ramp, independent of the two fast-positioning tables.
/// Integer rates and truncation match the vendor's 4 MHz motor timer.
pub fn scan_ramp(period: u32) -> [u16; 256] {
    let rate = |i: usize| (10_000.0 * (i as f64 / 255.0).powf(100.0 / 240.0)) as u32;
    std::array::from_fn(|i| {
        let steps = if i == 0 { rate(1) / 10 } else { rate(i) };
        (4_000_000 / steps).max(period) as u16
    })
}

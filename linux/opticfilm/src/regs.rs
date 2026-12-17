// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! GL128 register addresses and bits (sane-backends gl128_registers.h).

pub const REG_01: u16 = 0x01;
pub const REG_01_DVDSET: u8 = 0x20;
pub const REG_01_SHDAREA: u8 = 0x02;
pub const REG_01_SCAN: u8 = 0x01;

pub const REG_02: u16 = 0x02;
pub const REG_02_AGOHOME: u8 = 0x20;
pub const REG_02_MTRPWR: u8 = 0x10;
pub const REG_02_FASTFED: u8 = 0x08;
pub const REG_02_MOTOR_MASK: u8 = REG_02_MTRPWR | REG_02_AGOHOME | REG_02_FASTFED;

/// Lamp: XPASEL is held for every transparency operation, LAMPPWR gates the lamp.
pub const REG_03: u16 = 0x03;
pub const REG_03_XPASEL: u8 = 0x20;
pub const REG_03_LAMPPWR: u8 = 0x10;
/// Infrared LED: bit 2 of 0x37 (boots at 0xc0).
pub const REG_IR: u16 = 0x37;
pub const REG_IR_LED: u8 = 0x04;

pub const REG_CLRCNT: u16 = 0x0d;
pub const CLRCNT_ALL: u8 = 0x07;
pub const REG_START: u16 = 0x0f;
pub const START_GO: u8 = 0x01;

/// 24-bit big-endian line count (one per buffer row on the 8300i).
pub const REG_LINCNT: u16 = 0x25;
pub const REG_LPERIOD: u16 = 0x28;
pub const REG_DUMMY: u16 = 0x2b;
/// 16-bit big-endian; the ASIC scans at DPISET * 6 dpi.
pub const REG_DPISET: u16 = 0x2c;
pub const REG_DEPTH_A: u16 = 0x33;
pub const DEPTH16_A: u8 = 0x04;
pub const DEPTH8_A: u8 = 0x1f;
pub const REG_FEEDL: u16 = 0x3d;
pub const REG_EXPOSURE: u16 = 0x7d;
pub const REG_STRPIXEL: u16 = 0x82;
pub const REG_ENDPIXEL: u16 = 0x85;
/// 0xa0: fast-move step type in bits 5-3, scan step type in bits 2-0.
pub const REG_GPO_A3: u16 = 0xa3;
pub const REG_CLK_A: u16 = 0xa5;
pub const REG_CLK_B: u16 = 0xab;
pub const REG_DEPTH_B: u16 = 0xaf;
pub const DEPTH16_B: u8 = 0x46;
pub const DEPTH8_B: u8 = 0xff;

pub const REG_FE_INDEX: u16 = 0x51;
pub const REG_FE_HIGH: u16 = 0x5d;
pub const REG_FE_LOW: u16 = 0x5e;

pub const REG_STATUS: u16 = 0x101;
pub const REG_VALID_WORDS: u16 = 0x102;

/// Index of the vendor "feed probe" read (0x04 when a feed is done).
pub const FEED_PROBE_INDEX: u16 = 0x21;
pub const FEED_PROBE_DONE: u8 = 0x04;

pub const AHB_CHANNEL_R: u32 = 0x1000_0000;
pub const AHB_CHANNEL_G: u32 = 0x1000_4000;
pub const AHB_CHANNEL_B: u32 = 0x1000_8000;
pub const AHB_SLOPE_SCAN: u32 = 0x1000_c000;
pub const AHB_SLOPE_FAST: u32 = 0x1001_0000;
pub const AHB_SHADING: u32 = 0x1001_4000;
pub const AHB_CHANNELS: [u32; 3] = [AHB_CHANNEL_R, AHB_CHANNEL_G, AHB_CHANNEL_B];

/// Status register 0x101 (same layout as GL845's 0x41).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status(pub u8);

impl Status {
    pub fn buffer_empty(self) -> bool {
        self.0 & 0x40 != 0
    }
    pub fn feeding_finished(self) -> bool {
        self.0 & 0x20 != 0
    }
    pub fn at_home(self) -> bool {
        self.0 & 0x08 != 0
    }
    pub fn motor_enabled(self) -> bool {
        self.0 & 0x01 != 0
    }
    /// Status bytes that mean stationary data is ready.
    pub fn is_stationary_ready_code(self) -> bool {
        matches!(self.0, 0xbd | 0xa9 | 0xad | 0x9c)
    }
}

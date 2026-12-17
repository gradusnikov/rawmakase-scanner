// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Device state, boot, lamp and front end (gl128.cpp asic_boot(), set_fe(),
//! lamp helpers).

use std::time::Duration;

use crate::asic::Asic;
use crate::error::Result;
use crate::regs::*;
use crate::tables::{self, FE_INITIAL};
use crate::usb::Transport;

pub struct Device<T: Transport> {
    pub asic: Asic<T>,
    pub references: Vec<crate::calibration::Reference>,
    /// Analog front end registers 0x00-0x07 (gains at 2-4, offsets at 5-7).
    pub high_dpi: bool,
    pub pre_offset: bool,
    pub frontend: [u16; 8],
    /// A second lamp pulse train runs once per boot, before the first strip.
    pub lamp_boot_sequence_pending: bool,
    /// After a power cycle the lamp needs to warm up before calibration.
    pub lamp_warmup_pending: bool,
    /// The light `lamp_on` switches on.
    pub light: Light,
}

/// Light source of a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    White,
    Infrared,
}

impl<T: Transport> Device<T> {
    pub fn new(usb: T) -> Self {
        Self {
            asic: Asic::new(usb),
            references: Vec::new(),
            high_dpi: false,
            pre_offset: true,
            frontend: FE_INITIAL,
            lamp_boot_sequence_pending: false,
            lamp_warmup_pending: false,
            light: Light::White,
        }
    }

    /// Power-on/open initialization (sanei_genesys_asic_init + asic_boot), then
    /// the front end boot values.
    pub fn init(&mut self) -> Result<()> {
        // PWRBIT-style check on 0x06: set once the scanner has been booted
        // since power-on.
        let cold = self.asic.read(0x06)? & 0x10 == 0;
        if cold {
            self.references.clear();
        }
        self.boot(cold)?;
        self.set_fe_initial()
    }

    fn clock(&mut self, value: u8) -> Result<()> {
        self.asic.write_0x8c(0x10, value)?;
        self.asic.write_0x8c(0x13, value)
    }

    fn boot(&mut self, cold: bool) -> Result<()> {
        let a = &mut self.asic;
        a.write_ahb(0x000f_ff00, &[0; 34])?;
        let mut blob = [0; 34];
        blob[32] = 0x33;
        a.write_ahb(0x000f_ff01, &blob)?;
        let legacy = a.usb.legacy_clock();
        for &(addr, v) in tables::BOOT {
            a.set(addr, if addr == 0x36 && legacy { 0x04 } else { v })?;
        }
        // 8300i DRAM setup at the boot clock, followed by the slower scan
        // clock. Neither motor nor calibration may run at the boot clock.
        self.clock(0x0e)?;
        for (addr, v) in [(0x0b, 0x84), (0x13, 0x0f), (0x0b, 0x8c)] {
            self.asic.set(addr, v)?;
        }
        for &(addr, v) in tables::MEMORY {
            self.asic.set(addr, v)?;
        }
        self.set_fe_initial()?;
        for &(addr, v) in tables::GPO {
            self.asic.set(addr, v)?;
        }
        self.upload_calibration_tables()?;
        self.clock(0x0e)?;
        self.clock(0x0d)?;
        self.asic.set(0x0b, 0x6c)?;
        self.asic.set(0x13, 8)?;
        self.lamp_boot_sequence_pending = true;
        self.lamp_warmup_pending = cold;
        Ok(())
    }

    /// Writes the front end registers 0x00-0x07.
    pub fn write_frontend(&mut self) -> Result<()> {
        for (addr, value) in self.frontend.into_iter().enumerate() {
            self.asic.write_fe(addr as u8, value)?;
        }
        Ok(())
    }

    pub fn set_fe_initial(&mut self) -> Result<()> {
        self.frontend = FE_INITIAL;
        self.write_frontend()
    }

    pub fn set_fe_codes(&mut self, gains: [u16; 3], offsets: [u16; 3]) -> Result<()> {
        self.frontend[2..5].copy_from_slice(&gains);
        self.frontend[5..8].copy_from_slice(&offsets);
        self.write_frontend()
    }

    /// The selected light on: the white lamp (0x03 LAMPPWR), or the infrared
    /// LED (0x37 bit 2) with the white lamp off.
    pub fn lamp_on(&mut self) -> Result<()> {
        match self.light {
            Light::White => {
                self.asic.set(REG_03, REG_03_XPASEL | REG_03_LAMPPWR)?;
                self.ir_led(false)
            }
            Light::Infrared => {
                self.asic.set(REG_03, REG_03_XPASEL)?;
                self.ir_led(true)
            }
        }
    }

    /// White lamp and infrared LED off. 0x37 is written only to clear the
    /// LED: writing it as well keeps the white lamp lit.
    pub fn lamp_off(&mut self) -> Result<()> {
        self.asic.set(REG_03, REG_03_XPASEL)?;
        self.ir_led(false)
    }

    // The hardware reads back 0xb0 or 0xf0. Preserve that when setting the
    // IR bit, and restore the known white-light value before a color pass.
    fn ir_led(&mut self, on: bool) -> Result<()> {
        if on {
            let value = self.asic.read(REG_IR)?;
            self.asic.set(REG_IR, value | REG_IR_LED)
        } else if self.light == Light::Infrared || self.asic.shadow_get(REG_IR) & REG_IR_LED != 0 {
            self.asic.set(REG_IR, 0xc0)
        } else {
            Ok(())
        }
    }

    /// Lamp control pulses on 0x03, 1.5 ms apart. The lamp driver keeps the
    /// state they set until the next power cycle.
    pub fn lamp_pulses(&mut self, values: &[u8]) -> Result<()> {
        for (i, &v) in values.iter().enumerate() {
            if i > 0 {
                self.asic.sleep(Duration::from_micros(1500));
            }
            self.asic.write(REG_03, v)?;
        }
        if let Some(&last) = values.last() {
            self.asic.shadow.insert(REG_03, last);
        }
        Ok(())
    }

    /// Sensor timing registers, except the per-pass ones; optionally shadowed.
    pub fn write_sensor_regs(&mut self, shadow: bool) -> Result<()> {
        for &(addr, value) in tables::SENSOR_REGS {
            if shadow {
                self.asic.set(addr, value)?;
            } else {
                self.asic.write(addr, value)?;
            }
        }
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        self.lamp_off()?;
        self.asic.write(REG_03, 0)
    }
}

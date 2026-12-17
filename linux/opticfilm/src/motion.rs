// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Two positioning feeds and automatic return, following pyopticfilm
//! Gl128.position_for_full_frame_scan and Gl128.stop_motor.
use crate::{
    device::Device,
    error::{Result, bail},
    regs::*,
    tables::{self, Mode},
    usb::Transport,
};
use std::time::Duration;

impl<T: Transport> Device<T> {
    pub fn wait_home(&mut self) -> Result<()> {
        let deadline = self.asic.now() + Duration::from_secs(60);
        loop {
            let status = self.asic.status_reliable()?;
            if status.at_home() && !status.motor_enabled() {
                return Ok(());
            }
            if self.asic.now() >= deadline {
                bail!("The carriage did not park. Power-cycle the scanner.")
            }
            self.asic.sleep(Duration::from_millis(50));
        }
    }

    pub fn require_home(&mut self) -> Result<()> {
        let status = self.asic.status_reliable()?;
        if !status.at_home() || status.motor_enabled() {
            bail!("Carriage is not idle at home. Power-cycle the scanner.")
        }
        Ok(())
    }

    fn wait_idle(&mut self) -> Result<()> {
        let deadline = self.asic.now() + Duration::from_secs(2);
        while self.asic.status_reliable()?.motor_enabled() {
            if self.asic.now() >= deadline {
                bail!("Scanner motor did not stop. Power-cycle the scanner.")
            }
            self.asic.sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    // Never use the reference probe as an end-of-travel signal for feed 2.
    // It can return success almost immediately while the motor is still on.
    fn feed(&mut self, mode: Mode, reference: bool) -> Result<()> {
        self.wait_idle()?;
        let (steps, ramp, timeout) = if reference {
            (tables::REFERENCE_STEPS, tables::SLOPE_SLOW, 2500)
        } else {
            (mode.feed, tables::SLOPE_FAST, 15000)
        };
        let a = &mut self.asic;
        for (&addr, &value) in &a.shadow.clone() {
            let v = match addr {
                REG_02 | REG_CLRCNT | REG_START | 0x25..=0x27 | 0x3d..=0x3f => continue,
                REG_01 => 0x22,
                0x05 => 0x48,
                REG_DEPTH_B if reference => 0x7f,
                REG_DUMMY => mode.timing.white.dummy,
                _ => value,
            };
            a.write(addr, v)?;
        }
        a.write24(REG_FEEDL, steps)?;
        a.write(REG_02, REG_02_MTRPWR | REG_02_FASTFED)?;
        self.upload_slope(ramp)?;
        let a = &mut self.asic;
        // On a warm 8300i the previous move's completion can survive START.
        // Drain it and require a fresh transition after the motor starts.
        if reference {
            a.feed_probe()?;
        }
        a.write(REG_START, START_GO)?;
        let deadline = a.now() + Duration::from_millis(timeout);
        let mut moving = false;
        let mut left_home = false;
        let mut probe_armed = false;
        let mut next_status = a.now();
        loop {
            if a.now() >= deadline {
                bail!("8300i feed timed out. Power-cycle the scanner.")
            }
            if moving && reference {
                if a.feed_probe()? != FEED_PROBE_DONE {
                    probe_armed = true;
                } else if left_home {
                    if !probe_armed {
                        bail!("Stale position signal. Power-cycle the scanner.")
                    }
                    break;
                }
            }
            if a.now() >= next_status {
                let status = a.status_reliable()?;
                left_home |= !status.at_home();
                if moving && left_home && status.feeding_finished() && !status.motor_enabled() {
                    break;
                }
                moving |= status.motor_enabled();
                next_status = a.now() + Duration::from_millis(50);
            }
            a.sleep(Duration::from_millis(if reference { 2 } else { 50 }));
        }
        a.write(REG_02, REG_02_FASTFED)?;
        a.write24(REG_FEEDL, 1)?;
        self.wait_idle()
    }

    pub fn position(&mut self, mode: Mode) -> Result<()> {
        self.require_home()?;
        self.asic.write(REG_01, 0x22)?;
        self.asic.write(REG_02, 0x78)?;
        self.feed(mode, true)?;
        if self.asic.status_reliable()?.at_home() {
            bail!("Reference feed failed to leave home. Power-cycle the scanner.")
        }
        self.feed(mode, false)?;
        if self.asic.status_reliable()?.at_home() {
            bail!("Carriage did not leave home")
        }
        Ok(())
    }

    pub fn park(&mut self) -> Result<()> {
        for v in [0x30, 0x20] {
            self.asic.write(REG_03, v)?;
        }
        self.asic.write(REG_01, 0x22)?;
        for v in [0x10, 0x00, 0x20, 0x30, 0x20, 0x30] {
            self.asic.write(REG_03, v)?;
        }
        self.wait_home()
    }
}

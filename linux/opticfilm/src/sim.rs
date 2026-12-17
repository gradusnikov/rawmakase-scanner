// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! A simulated scanner for running the driver without hardware: a register
//! file, a carriage that is home / moving / out, and a virtual clock. Its
//! status answers are just enough for every wait loop in the driver; it does
//! not model optical response or physical movement.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::error::Result;
use crate::regs::*;
use crate::usb::Transport;

const FEED_DURATION: Duration = Duration::from_millis(300);
/// Strip and image data: mid-gray, so the calibration's lamp checks pass.
const DATA_BYTE: u8 = 0x80;

pub struct SimTransport {
    regs: HashMap<u16, u8>,
    pub strip_byte: u8,
    pub home: bool,
    pub jammed: bool,
    pub stale_probe: bool,
    pub premature_stop: bool,
    pub short_read: bool,
    pub image_bytes: usize,
    image: bool,
    pub starts: usize,
    motor_until: Option<Instant>,
    epoch: Instant,
    elapsed: Duration,
}

impl Default for SimTransport {
    fn default() -> Self {
        // 0x06 bit 4 set: warm, as after a previous session (no lamp warm-up).
        let regs = HashMap::from([(0x06, 0x18)]);
        Self {
            regs,
            strip_byte: DATA_BYTE,
            home: true,
            jammed: false,
            stale_probe: false,
            premature_stop: false,
            short_read: false,
            image: false,
            image_bytes: 0,
            starts: 0,
            motor_until: None,
            epoch: Instant::now(),
            elapsed: Duration::ZERO,
        }
    }
}

impl SimTransport {
    fn motor_running(&self) -> bool {
        self.motor_until
            .is_some_and(|t| self.jammed || self.now() < t)
    }

    fn status(&self) -> u8 {
        let mut s = 0x80 | 0x04; // PWRBIT, LAMPSTS; buffer never empty
        if self.home || self.stale_completion() {
            s |= 0x08;
        }
        if self.motor_running() {
            s |= 0x01;
        } else if self.motor_until.is_some() {
            s |= 0x20; // FEEDFSH
        }
        s
    }

    fn stale_completion(&self) -> bool {
        self.stale_probe
            && self
                .motor_until
                .is_some_and(|end| self.now() < end - FEED_DURATION + Duration::from_millis(70))
    }

    fn write_register(&mut self, addr: u16, value: u8) {
        if addr == REG_02 && value == REG_02_FASTFED && self.stale_completion() {
            self.premature_stop = true;
        }
        self.regs.insert(addr, value);
        let motor = self.regs.get(&REG_02).copied().unwrap_or(0);
        if addr == REG_START && value == START_GO {
            self.starts += 1;
            if motor & REG_02_FASTFED != 0 {
                self.home = false;
                self.motor_until = Some(self.now() + FEED_DURATION);
            } else if motor & (REG_02_MTRPWR | REG_02_AGOHOME) != 0 {
                // White strip or image pass: the carriage moves.
                self.home = false;
            }
        }
        // Ending an image pass with AGOHOME armed parks the carriage.
        if addr == REG_01 && value & REG_01_SCAN == 0 && motor & REG_02_AGOHOME != 0 {
            self.home = true;
            self.motor_until = None;
        }
    }

    fn read_register(&self, addr: u16) -> u8 {
        match addr {
            REG_STATUS => self.status(),
            0x102 | 0x103 => 0x00,
            0x104 => 0x81,
            0x105 => 0x80,
            _ => self.regs.get(&addr).copied().unwrap_or(0),
        }
    }
}

impl Transport for SimTransport {
    fn control_out(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
        if request == 4 && value == 0x82 {
            self.image = index == 8;
        }
        // Register write: REQUEST_BUFFER, VALUE_SET_REGISTER (+0x100 for high addresses).
        if request == 0x04 && value & 0xff == 0x83 && data.len() == 2 {
            let addr = u16::from(data[0]) | (value & 0x100);
            self.write_register(addr, data[1]);
        }
        Ok(())
    }

    fn control_in(&mut self, request: u8, value: u16, index: u16, len: u16) -> Result<Vec<u8>> {
        Ok(match (request, value & 0xff, index) {
            // Register read: address in the index's high byte.
            (0x04, 0x8e, _) => vec![self.read_register((index >> 8) | (value & 0x100)), 0x55],
            // Feed probe.
            (0x0c, 0x8e, 0x21) => {
                vec![if self.stale_completion()
                    || (self.motor_until.is_some() && !self.motor_running())
                {
                    FEED_PROBE_DONE
                } else {
                    0
                }]
            }
            // USB speed (bit 3 clear: USB 2.0) and anything else.
            _ => vec![0; len as usize],
        })
    }

    fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>> {
        if self.image {
            self.image_bytes += len;
            if self.short_read {
                return Ok(vec![]);
            }
        }
        Ok(vec![
            if self.image {
                DATA_BYTE
            } else {
                self.strip_byte
            };
            len
        ])
    }

    fn bulk_out(&mut self, _data: &[u8]) -> Result<()> {
        Ok(())
    }

    fn sleep(&mut self, duration: Duration) {
        self.elapsed += duration;
    }

    fn now(&self) -> Instant {
        self.epoch + self.elapsed
    }
}

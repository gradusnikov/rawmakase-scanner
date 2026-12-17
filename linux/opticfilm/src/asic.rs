// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! GL128 USB protocol: registers, front end, AHB uploads and bulk reads
//! (sane-backends scanner_interface_usb.cpp, GL124-family paths).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::error::{Result, bail};
use crate::regs::{self, Status};
use crate::trace::Trace;
use crate::usb::Transport;

const REQUEST_REGISTER: u8 = 0x0c;
const REQUEST_BUFFER: u8 = 0x04;
const VALUE_BUFFER: u16 = 0x82;
const VALUE_SET_REGISTER: u16 = 0x83;
const VALUE_BUF_ENDACCESS: u16 = 0x8c;
const VALUE_GET_REGISTER: u16 = 0x8e;
/// Largest bulk chunk per header (sanei_genesys_get_bulk_max_size).
const BULK_MAX: usize = 0xf000;
/// Fixed AHB address of the bulk-read preamble on GL124-family chips.
const BULK_READ_ADDR: u32 = 0x1000_0000;

/// The ASIC behind a transport, with a shadow of the registers the driver has
/// set (SANE's `dev->reg`): the image pass writes the whole shadow out.
pub struct Asic<T: Transport> {
    pub usb: T,
    pub shadow: BTreeMap<u16, u8>,
    pub trace: Trace,
}

impl<T: Transport> Asic<T> {
    pub fn new(usb: T) -> Self {
        Self {
            usb,
            shadow: BTreeMap::new(),
            trace: Trace::default(),
        }
    }

    pub fn write(&mut self, addr: u16, value: u8) -> Result<()> {
        let request_value = VALUE_SET_REGISTER | if addr > 0xff { 0x100 } else { 0 };
        self.usb
            .control_out(REQUEST_BUFFER, request_value, 0, &[addr as u8, value])?;
        self.trace.op(format_args!("W {addr:#04x} {value:#04x}"));
        Ok(())
    }

    /// Writes a register and records it in the shadow.
    pub fn set(&mut self, addr: u16, value: u8) -> Result<()> {
        self.write(addr, value)?;
        self.shadow.insert(addr, value);
        Ok(())
    }

    pub fn read(&mut self, addr: u16) -> Result<u8> {
        let request_value = VALUE_GET_REGISTER | if addr > 0xff { 0x100 } else { 0 };
        let index = ((u32::from(addr) << 8) as u16).wrapping_add(0x22);
        let data = self
            .usb
            .control_in(REQUEST_BUFFER, request_value, index, 2)?;
        if data.len() < 2 || data[1] != 0x55 {
            bail!("invalid register read of {addr:#x} (scanner unplugged?)");
        }
        self.trace
            .op(format_args!("R {addr:#04x} {:#04x}", data[0]));
        Ok(data[0])
    }

    pub fn shadow_get(&self, addr: u16) -> u8 {
        self.shadow.get(&addr).copied().unwrap_or(0)
    }

    /// 16/24-bit big-endian values in the shadow only (SANE's init_reg16/24).
    pub fn shadow_set16(&mut self, addr: u16, value: u32) {
        self.shadow.insert(addr, (value >> 8) as u8);
        self.shadow.insert(addr + 1, value as u8);
    }
    pub fn shadow_set24(&mut self, addr: u16, value: u32) {
        self.shadow.insert(addr, (value >> 16) as u8);
        self.shadow.insert(addr + 1, (value >> 8) as u8);
        self.shadow.insert(addr + 2, value as u8);
    }

    pub fn write24(&mut self, addr: u16, value: u32) -> Result<()> {
        self.write(addr, (value >> 16) as u8)?;
        self.write(addr + 1, (value >> 8) as u8)?;
        self.write(addr + 2, value as u8)
    }

    /// Writes every shadowed register in address order (SANE's write_registers(dev->reg)).
    pub fn write_shadow(&mut self) -> Result<()> {
        let regs: Vec<(u16, u8)> = self.shadow.iter().map(|(&a, &v)| (a, v)).collect();
        for (addr, value) in regs {
            self.write(addr, value)?;
        }
        Ok(())
    }

    /// Analog front end register, through the 0x51/0x5d/0x5e bridge.
    pub fn write_fe(&mut self, addr: u8, value: u16) -> Result<()> {
        self.trace.op(format_args!("FE {addr:#04x} {value:#04x}"));
        self.write(regs::REG_FE_INDEX, addr)?;
        self.write(regs::REG_FE_HIGH, (value >> 8) as u8)?;
        self.write(regs::REG_FE_LOW, value as u8)
    }

    pub fn write_0x8c(&mut self, index: u8, value: u8) -> Result<()> {
        self.usb.control_out(
            REQUEST_REGISTER,
            VALUE_BUF_ENDACCESS,
            index.into(),
            &[value],
        )?;
        self.trace.op(format_args!("8C {index:#04x} {value:#04x}"));
        Ok(())
    }

    /// Uploads a table to AHB memory (slopes, exposure, shading).
    pub fn write_ahb(&mut self, addr: u32, data: &[u8]) -> Result<()> {
        let size = data.len() as u32;
        let mut header = [0u8; 8];
        header[..4].copy_from_slice(&addr.to_le_bytes());
        header[4..].copy_from_slice(&size.to_le_bytes());
        self.usb
            .control_out(REQUEST_BUFFER, VALUE_BUFFER, 0x01, &header)?;
        for chunk in data.chunks(BULK_MAX) {
            self.usb.bulk_out(chunk)?;
        }
        self.trace.op(format_args!("AHB {addr:#04x} {size}"));
        Ok(())
    }

    // Calibration RAM has one announce for the entire strip. The live
    // stream uses wIndex=8 and a new announce at every chunk boundary.
    pub fn bulk_read(&mut self, size: usize) -> Result<Vec<u8>> {
        self.read_stream(size, false, |_| true)
    }

    pub fn read_stream(
        &mut self,
        size: usize,
        image: bool,
        mut progress: impl FnMut(usize) -> bool,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.try_reserve_exact(size)
            .map_err(|_| crate::Error::Device("Not enough memory for the scan".into()))?;
        let mut received = 0;
        let mut cancelled = false;
        while received < size {
            let block = (size - received).min(BULK_MAX);
            if image || received == 0 {
                let mut header = [0; 8];
                header[..4].copy_from_slice(&BULK_READ_ADDR.to_le_bytes());
                let count = if image { block } else { size };
                header[4..].copy_from_slice(&(count as u32).to_le_bytes());
                self.usb.control_out(
                    REQUEST_BUFFER,
                    VALUE_BUFFER,
                    if image { 8 } else { 0 },
                    &header,
                )?;
            }
            let data = self.usb.bulk_in(block)?;
            if data.len() != block {
                bail!("Short scanner read at {received} of {size} bytes");
            }
            received += block;
            // Stopping bulk reads mid-pass can leave the 8300i away from
            // home even with AGOHOME armed. Drain to the last byte, while
            // still reporting progress, and discard cancelled image data.
            if !progress(received) && !cancelled {
                cancelled = true;
                out = Vec::new();
            }
            if !cancelled {
                out.extend_from_slice(&data);
            }
        }
        crate::check(!cancelled)?;
        Ok(out)
    }

    /// True when the scanner is on a USB 2.0 (high speed) link.
    pub fn is_usb2(&mut self) -> Result<bool> {
        let data = self
            .usb
            .control_in(REQUEST_REGISTER, VALUE_GET_REGISTER, 0x00, 1)?;
        Ok(data.first().is_some_and(|v| v & 0x08 == 0))
    }

    /// Vendor feed probe (0x04 when a positioning feed is done).
    pub fn feed_probe(&mut self) -> Result<u8> {
        let data = self.usb.control_in(
            REQUEST_REGISTER,
            VALUE_GET_REGISTER,
            regs::FEED_PROBE_INDEX,
            1,
        )?;
        Ok(data.first().copied().unwrap_or(0))
    }

    pub fn status(&mut self) -> Result<Status> {
        Ok(Status(self.read(regs::REG_STATUS)?))
    }

    /// The first status read after an operation can be stale.
    pub fn status_reliable(&mut self) -> Result<Status> {
        self.status()?;
        self.status()
    }

    pub fn valid_words(&mut self) -> Result<u32> {
        let mut words = u32::from(self.read(regs::REG_VALID_WORDS)? & 0x03);
        for i in 1..4 {
            words = words * 256 + u32::from(self.read(regs::REG_VALID_WORDS + i)?);
        }
        Ok(words)
    }

    pub fn sleep(&mut self, duration: Duration) {
        self.usb.sleep(duration);
    }

    pub fn now(&self) -> Instant {
        self.usb.now()
    }
}

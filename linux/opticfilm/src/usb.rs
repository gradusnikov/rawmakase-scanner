// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! USB transport: vendor control transfers plus the bulk endpoints.

use std::time::{Duration, Instant};

use nusb::MaybeFuture;
use nusb::transfer::{Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Out, Recipient};

use crate::error::{Error, Result};

pub const VENDOR_ID: u16 = 0x07b3;
pub const PRODUCT_ID: u16 = 0x181f;

const EP_BULK_IN: u8 = 0x81;
const EP_BULK_OUT: u8 = 0x02;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Everything the driver needs from the device. Time goes through the
/// transport too, so a simulated device can run the driver on a virtual clock.
pub trait Transport {
    fn control_out(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()>;
    fn control_in(&mut self, request: u8, value: u16, index: u16, len: u16) -> Result<Vec<u8>>;
    /// Reads up to `len` bytes from the bulk IN endpoint.
    fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>>;
    fn bulk_out(&mut self, data: &[u8]) -> Result<()>;

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn legacy_clock(&self) -> bool {
        false
    }
}

pub struct NusbTransport {
    pub id: nusb::DeviceId,
    interface: nusb::Interface,
    ep_in: nusb::Endpoint<Bulk, In>,
    ep_out: nusb::Endpoint<Bulk, Out>,
    legacy: bool,
}

fn discover() -> Result<nusb::DeviceInfo> {
    if !std::path::Path::new("/sys/bus/usb/devices").is_dir()
        || !std::path::Path::new("/dev/bus/usb").is_dir()
    {
        return Err(Error::Usb("No Linux USB bus visible. In WSL or a VM, attach the scanner via USB passthrough. Select Demo to try the app.".into()));
    }
    let mut devices = nusb::list_devices()
        .wait()
        .map_err(usb_err)?
        .filter(|d| d.vendor_id() == VENDOR_ID && d.product_id() == PRODUCT_ID);
    let device = devices.next().ok_or(Error::NotFound)?;
    if devices.next().is_some() {
        return Err(Error::Usb("Connect only one 8300i at a time.".into()));
    }
    Ok(device)
}

impl NusbTransport {
    /// Claim only the exact 8300i. No port reset or detaching another driver.
    pub fn open() -> Result<Self> {
        let info = discover()?;
        if info.speed() == Some(nusb::Speed::Full) || info.speed() == Some(nusb::Speed::Low) {
            return Err(Error::Usb(
                "The 8300i requires a high-speed USB connection.".into(),
            ));
        }
        let legacy = info.serial_number().is_some_and(|s| s.trim() != "20241113");
        let device = info.open().wait().map_err(|e| {
            Error::Usb(format!(
                "Cannot open 8300i. Check USB permissions and the udev rule. {e}"
            ))
        })?;
        let interface = device.claim_interface(0).wait().map_err(|e| {
            Error::Usb(format!(
                "Cannot claim the scanner. Close other scanning apps. {e}"
            ))
        })?;
        let ep_in = interface
            .endpoint::<Bulk, In>(EP_BULK_IN)
            .map_err(usb_err)?;
        let ep_out = interface
            .endpoint::<Bulk, Out>(EP_BULK_OUT)
            .map_err(usb_err)?;
        Ok(Self {
            id: info.id(),
            interface,
            ep_in,
            ep_out,
            legacy,
        })
    }
}

impl Transport for NusbTransport {
    fn control_out(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
        self.interface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value,
                    index,
                    data,
                },
                Duration::from_secs(2),
            )
            .wait()
            .map_err(usb_err)
    }

    fn control_in(&mut self, request: u8, value: u16, index: u16, len: u16) -> Result<Vec<u8>> {
        self.interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value,
                    index,
                    length: len,
                },
                Duration::from_secs(2),
            )
            .wait()
            .map_err(usb_err)
    }

    fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>> {
        // IN requests must be whole packets; the device ends the transfer
        // with a short packet after the announced size.
        let packet = self.ep_in.max_packet_size();
        let requested = len.div_ceil(packet) * packet;
        let completion = self
            .ep_in
            .transfer_blocking(Buffer::new(requested), TIMEOUT);
        completion.status.map_err(usb_err)?;
        let mut data = completion.buffer.into_vec();
        if completion.actual_len != len {
            return Err(Error::Usb(format!(
                "Expected {len} scanner bytes, got {}",
                completion.actual_len
            )));
        }
        data.truncate(completion.actual_len);
        Ok(data)
    }

    fn bulk_out(&mut self, data: &[u8]) -> Result<()> {
        let completion = self.ep_out.transfer_blocking(data.to_vec().into(), TIMEOUT);
        completion.status.map_err(usb_err)?;
        if completion.actual_len != data.len() {
            return Err(Error::Usb("Short scanner write".into()));
        }
        Ok(())
    }

    fn legacy_clock(&self) -> bool {
        self.legacy
    }
}

fn usb_err(e: impl std::fmt::Display) -> Error {
    Error::Usb(e.to_string())
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! USB transport: vendor control transfers plus the bulk endpoints.

use std::time::{Duration, Instant};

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

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::NusbTransport as PlatformUsb;
#[cfg(not(windows))]
pub type DeviceId = nusb::DeviceId;

#[cfg(windows)]
mod usbscan;
#[cfg(windows)]
pub use usbscan::UsbScan as PlatformUsb;
#[cfg(windows)]
pub type DeviceId = u32;

// USBScan selects the default bulk pipes for ReadFile and WriteFile. Only
// accept an unambiguous high-speed pair, regardless of descriptor order.
#[cfg(any(windows, test))]
fn usbscan_packet(mut bulk: impl Iterator<Item = (u8, u16)>) -> Result<usize> {
    match (bulk.next(), bulk.next(), bulk.next()) {
        (Some((EP_BULK_IN, 512)), Some((EP_BULK_OUT, 512)), None)
        | (Some((EP_BULK_OUT, 512)), Some((EP_BULK_IN, 512)), None) => Ok(512),
        _ => Err(Error::Usb(
            "Expected a single high-speed 8300i bulk pair".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usbscan_accepts_only_the_expected_high_speed_pipes() {
        let input = (0x81, 512);
        let output = (0x02, 512);
        for pair in [[input, output], [output, input]] {
            assert_eq!(usbscan_packet(pair.into_iter()).unwrap(), 512);
        }
        for pipes in [
            vec![],
            vec![input],
            vec![input, input],
            vec![output, (0x83, 512)],
            vec![input, (0x02, 64)],
            vec![output, input, (0x83, 512)],
        ] {
            assert!(usbscan_packet(pipes.into_iter()).is_err());
        }
    }
}

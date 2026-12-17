// SPDX-License-Identifier: GPL-3.0-or-later
//! Microsoft's still-image USB interface (Windows SDK usbscan.h).
//! Keep a single exclusive handle from discovery through automatic parking.
use super::*;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::size_of_val;
use std::{
    fs::OpenOptions,
    mem::size_of,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Usb::*},
        System::IO::DeviceIoControl,
    },
    core::GUID,
};
const IMAGE: GUID = GUID::from_u128(0x6bdd1fc6_810f_11d0_bec7_08002be2092f);

pub struct UsbScan {
    pub id: DeviceId,
    file: File,
    packet: usize,
    legacy: bool,
}

fn check(rc: u32) -> Result<()> {
    if rc != CR_SUCCESS {
        return Err(Error::Usb(format!("Windows device query failed ({rc:#x})")));
    }
    Ok(())
}
fn entries(buf: &[u16]) -> impl Iterator<Item = &[u16]> {
    buf.split(|&v| v == 0).take_while(|s| !s.is_empty())
}

impl UsbScan {
    pub fn open() -> Result<Self> {
        let mut count = 0;
        let mut node = 0;
        let usb = windows_sys::core::w!("USB");
        let flags = CM_GETIDLIST_FILTER_PRESENT | CM_GETIDLIST_FILTER_ENUMERATOR;
        // Windows returns multi-strings in UTF-16 code units.
        unsafe {
            check(CM_Get_Device_ID_List_SizeW(&mut count, usb, flags))?;
        }
        let mut ids = vec![0u16; count as usize];
        unsafe {
            check(CM_Get_Device_ID_ListW(usb, ids.as_mut_ptr(), count, flags))?;
        }
        let mut targets = entries(&ids).filter(|s| {
            String::from_utf16_lossy(s)
                .to_ascii_uppercase()
                .starts_with("USB\\VID_07B3&PID_181F\\")
        });
        let mut id = targets.next().ok_or(Error::NotFound)?.to_owned();
        if targets.next().is_some() {
            return Err(Error::Usb("Connect only one 8300i".into()));
        }
        id.push(0);
        let mut service = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&service) as u32;
        unsafe {
            check(CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0))?;
            check(CM_Get_DevNode_Registry_PropertyW(
                node,
                CM_DRP_SERVICE,
                null_mut(),
                service.as_mut_ptr().cast(),
                &mut bytes,
                0,
            ))?;
        }
        let service = String::from_utf16_lossy(
            entries(&service)
                .next()
                .ok_or_else(|| Error::Usb("No scanner driver service".into()))?,
        );
        if !service.eq_ignore_ascii_case("usbscan") {
            return Err(Error::Usb(format!(
                "Expected Microsoft USBScan, found {service}."
            )));
        }
        unsafe {
            check(CM_Get_Device_Interface_List_SizeW(
                &mut count,
                &IMAGE,
                id.as_ptr(),
                0,
            ))?;
        }
        let mut paths = vec![0u16; count as usize];
        unsafe {
            check(CM_Get_Device_Interface_ListW(
                &IMAGE,
                id.as_ptr(),
                paths.as_mut_ptr(),
                count,
                0,
            ))?;
        }
        let path = entries(&paths)
            .next()
            .ok_or_else(|| Error::Usb("No still-image interface on this 8300i".into()))?;
        // Only use the instance suffix as a serial for devices whose bus
        // reports a unique ID. Otherwise Windows generates a location ID.
        let mut caps = 0u32;
        let mut len = 4;
        unsafe {
            check(CM_Get_DevNode_Registry_PropertyW(
                node,
                CM_DRP_CAPABILITIES,
                null_mut(),
                std::ptr::from_mut(&mut caps).cast(),
                &mut len,
                0,
            ))?;
        }
        let instance = String::from_utf16_lossy(&id[..id.len() - 1]);
        let legacy = caps & CM_DEVCAP_UNIQUEID != 0 && !instance.ends_with("\\20241113");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(std::ffi::OsString::from_wide(path))
            .map_err(|e| {
                Error::Usb(format!(
                    "Cannot open the 8300i. Close other scanning apps. {e}"
                ))
            })?;
        let mut dev = Self {
            id: node,
            file,
            packet: 0,
            legacy,
        };
        let mut desc = DEVICE_DESCRIPTOR::default();
        let n = dev.ioctl(
            IOCTL_GET_DEVICE_DESCRIPTOR,
            &(),
            std::slice::from_mut(&mut desc),
        )?;
        if n < 6 || (desc.usVendorId, desc.usProductId) != (VENDOR_ID, PRODUCT_ID) {
            return Err(Error::Usb("Unconfirmed scanner descriptor".into()));
        }
        let mut pipes = USBSCAN_PIPE_CONFIGURATION::default();
        let n = dev.ioctl(
            IOCTL_GET_PIPE_CONFIGURATION,
            &(),
            std::slice::from_mut(&mut pipes),
        )?;
        let count = pipes.NumberOfPipes as usize;
        if count > pipes.PipeInfo.len() || n < 4 + count * size_of::<USBSCAN_PIPE_INFORMATION>() {
            return Err(Error::Usb("Incomplete USB pipe information".into()));
        }
        let bulk = pipes.PipeInfo[..count]
            .iter()
            .filter(|p| p.PipeType == USBSCAN_PIPE_BULK)
            .map(|p| (p.EndpointAddress, p.MaximumPacketSize));
        dev.packet = usbscan_packet(bulk)?;
        let seconds = TIMEOUT.as_secs() as u32;
        let timeout = USBSCAN_TIMEOUT {
            TimeoutRead: seconds,
            TimeoutWrite: seconds,
            TimeoutEvent: seconds,
        };
        dev.ioctl(IOCTL_SET_TIMEOUT, &timeout, &mut [] as &mut [u8])?;
        Ok(dev)
    }

    fn ioctl<I, O>(&self, code: u32, input: &I, output: &mut [O]) -> Result<usize> {
        let mut done = 0;
        let ip = if size_of::<I>() == 0 {
            null()
        } else {
            std::ptr::from_ref(input).cast()
        };
        let op = if output.is_empty() {
            null_mut()
        } else {
            output.as_mut_ptr().cast()
        };
        // SAFETY: private callers supply the matching SDK buffers. The file
        // is synchronous, so all buffers stay valid through completion.
        if unsafe {
            DeviceIoControl(
                self.file.as_raw_handle(),
                code,
                ip,
                size_of::<I>() as u32,
                op,
                size_of_val(output) as u32,
                &mut done,
                null_mut(),
            )
        } == 0
        {
            return Err(Error::Usb(format!(
                "USBScan {code:#x}: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(done as usize)
    }

    fn vendor(
        &self,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        read: bool,
    ) -> Result<()> {
        // IOCTL_SEND_USB_REQUEST requires the same data pointer in the
        // request and the output buffer, including on host-to-device writes.
        let req = IO_BLOCK_EX {
            uOffset: value.into(),
            uLength: data.len() as u32,
            pbyData: data.as_mut_ptr(),
            uIndex: index.into(),
            bRequest: request,
            bmRequestType: if read { 0xc0 } else { 0x40 },
            fTransferDirectionIn: u8::from(read),
        };
        let n = self.ioctl(IOCTL_SEND_USB_REQUEST, &req, data)?;
        if (read || n != 0) && n != data.len() {
            return Err(Error::Usb(format!(
                "Incomplete USBScan control transfer ({n}/{})",
                data.len()
            )));
        }
        Ok(())
    }
}

impl Transport for UsbScan {
    fn control_in(&mut self, request: u8, value: u16, index: u16, len: u16) -> Result<Vec<u8>> {
        let mut data = vec![0; len as usize];
        self.vendor(request, value, index, &mut data, true)?;
        Ok(data)
    }
    fn control_out(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
        self.vendor(request, value, index, &mut data.to_vec(), false)
    }
    fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>> {
        let mut data = vec![0; len.div_ceil(self.packet) * self.packet];
        let n = self
            .file
            .read(&mut data)
            .map_err(|e| Error::Usb(format!("USBScan read: {e}")))?;
        if n != len {
            return Err(Error::Usb(format!("Expected {len} scanner bytes, got {n}")));
        }
        data.truncate(n);
        Ok(data)
    }
    fn bulk_out(&mut self, data: &[u8]) -> Result<()> {
        let n = self
            .file
            .write(data)
            .map_err(|e| Error::Usb(format!("USBScan write: {e}")))?;
        if n != data.len() {
            return Err(Error::Usb(format!(
                "Incomplete USBScan write ({n}/{})",
                data.len()
            )));
        }
        Ok(())
    }
    fn legacy_clock(&self) -> bool {
        self.legacy
    }
}

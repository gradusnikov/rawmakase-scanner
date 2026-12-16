//! WIA 2.0. All COM objects are created, used and released on the worker.
//! The transfer callback shares only atomics and an immutable destination.
use crate::capture::{Capabilities, Job, Progress};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows::Win32::{
    Devices::ImageAcquisition::*,
    Foundation::{E_ABORT, S_FALSE},
    System::Com::{StructuredStorage::*, *},
    UI::Shell::SHCreateStreamOnFileW,
};
use windows_core::{BSTR, Error, GUID, HSTRING, Interface, implement};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed once for each successful initialization on this thread.
        unsafe { CoUninitialize() }
    }
}

fn spec(id: u32) -> PROPSPEC {
    PROPSPEC {
        ulKind: PRSPEC_PROPID,
        Anonymous: PROPSPEC_0 { propid: id },
    }
}

struct Props(IWiaPropertyStorage);
impl Props {
    fn read(&self, id: u32) -> Result<PROPVARIANT> {
        let mut v = PROPVARIANT::default();
        // SAFETY: one ID and one initialized, owned result for the full call.
        unsafe {
            self.0.ReadMultiple(1, &spec(id), &mut v)?;
        }
        ensure!(!v.is_empty(), "Missing WIA property {id}");
        Ok(v)
    }

    fn string(&self, id: u32) -> Option<String> {
        BSTR::try_from(&self.read(id).ok()?)
            .ok()
            .map(|s| s.to_string())
    }

    fn number(&self, id: u32) -> Result<u32> {
        Ok(u32::try_from(&self.read(id)?)?)
    }

    fn write(&self, id: u32, v: PROPVARIANT) -> Result<()> {
        // SAFETY: both single-element inputs outlive the synchronous write.
        unsafe {
            self.0.WriteMultiple(1, &spec(id), &v, 2)?;
        }
        Ok(())
    }

    fn set(&self, id: u32, value: u32) -> Result<()> {
        if self.number(id).ok() != Some(value) {
            self.write(id, i32::try_from(value)?.into())
                .with_context(|| format!("Driver rejected WIA property {id} = {value}"))?;
        }
        Ok(())
    }

    fn values(&self, id: u32) -> Result<Vec<u32>> {
        let mut v = PROPVARIANT::default();
        let mut flags = 0;
        // SAFETY: storage for one property. Windows converts the returned vector
        // into a bounded slice, reporting the number of entries written.
        let mut data = [0i32; 256];
        let mut n = 0;
        unsafe {
            self.0
                .GetPropertyAttributes(1, &spec(id), &mut flags, &mut v)?;
            PropVariantToInt32Vector(&v, &mut data, &mut n)?;
        }
        let values = &data[..n as usize];
        if flags & WIA_PROP_RANGE != 0
            && let [min, _, max, step, ..] = *values
        {
            ensure!(
                step > 0 && min >= 0 && max <= 100_000,
                "Invalid driver range"
            );
            return Ok((min as u32..=max as u32).step_by(step as usize).collect());
        }
        ensure!(
            flags & WIA_PROP_LIST != 0 && n > 2,
            "No choices for WIA property {id}"
        );
        Ok(values[2..]
            .iter()
            .filter_map(|&v| u32::try_from(v).ok())
            .collect())
    }

    fn choices(&self, id: u32) -> Result<Vec<u32>> {
        self.values(id).or_else(|_| Ok(vec![self.number(id)?]))
    }

    fn format(&self, guid: GUID, bits: u32) -> Result<()> {
        // SAFETY: valid GUIDs and owned variants, converted by the property system.
        unsafe {
            if PropVariantToGUID(&self.read(WIA_IPA_FORMAT)?)? != guid {
                self.write(WIA_IPA_FORMAT, InitPropVariantFromCLSID(&guid)?)?;
            }
            self.set(WIA_IPA_DEPTH, bits)?;
            ensure!(
                PropVariantToGUID(&self.read(WIA_IPA_FORMAT)?)? == guid
                    && self.number(WIA_IPA_DEPTH)? == bits,
                "Transfer format or depth changed"
            );
        }
        Ok(())
    }

    fn select_rgb(&self, bits: u32) -> Result<()> {
        // Prefer TIFF at both depths so a profile supplied by the driver survives.
        // A 24-bit driver only has to offer BMP.
        match bits {
            24 => self
                .format(WiaImgFmt_TIFF, 24)
                .or_else(|_| self.format(WiaImgFmt_BMP, 24)),
            48 => self
                .format(WiaImgFmt_TIFF, 48)
                .context("48-bit TIFF unavailable. Try 24-bit RGB."),
            _ => anyhow::bail!("Unsupported RGB depth"),
        }
    }
}

fn with_scanner<T>(f: impl FnOnce(IWiaItem2, Props, String) -> Result<T>) -> Result<T> {
    // SAFETY: fresh worker thread. All interfaces drop before the apartment.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    let _apartment = Apartment;
    // SAFETY: WIA's local COM server is requested through its declared interface.
    let manager: IWiaDevMgr2 = unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER)? };
    let devices = unsafe { manager.EnumDeviceInfo(WIA_DEVINFO_ENUM_LOCAL as i32)? };
    let mut matched = None;
    loop {
        let mut info = None;
        let mut count = 0;
        // SAFETY: Next gets space for exactly one interface and a fetched count.
        unsafe {
            devices.Next(1, &mut info, &mut count)?;
        }
        let Some(info) = info else { break };
        let props = Props(info);
        let name = props.string(WIA_DIP_DEV_NAME).unwrap_or_default();
        let desc = props.string(WIA_DIP_DEV_DESC).unwrap_or_default();
        let pnp = props.string(WIA_DIP_PNP_ID).unwrap_or_default();
        if !crate::is_8300(&pnp, &name, &desc) {
            continue;
        }
        ensure!(matched.is_none(), "Connect just one OpticFilm 8300i.");
        matched = Some((
            props
                .string(WIA_DIP_DEV_ID)
                .context("Missing WIA device ID")?,
            name,
        ));
    }
    let (id, name) = matched.context("No 8300i in WIA. Check power, USB and the Plustek driver. Close other scanning apps and retry.")?;
    // SAFETY: the ID came from this manager. Keep the device root alive through transfer.
    let root = unsafe { manager.CreateDevice(0, &BSTR::from(id.as_str())) }
        .context("Cannot open the Plustek in WIA")?;
    let children = unsafe { root.EnumChildItems(None)? };
    let mut flatbed = None;
    let mut film = None;
    loop {
        let mut item = None;
        let mut count = 0;
        // SAFETY: one writable slot, as for the device enumerator.
        unsafe {
            children.Next(1, &mut item, &mut count)?;
        }
        let Some(item) = item else { break };
        match unsafe { item.GetItemCategory()? } {
            WIA_CATEGORY_FILM => {
                film = Some(item);
                break;
            }
            WIA_CATEGORY_FLATBED => flatbed = Some(item),
            _ => {}
        }
    }
    let is_film = film.is_some();
    let item = film
        .or(flatbed)
        .context("8300i has no WIA film or flatbed source")?;
    let props = Props(item.cast()?);
    // Keep the scanner from inverting the negative before Develop sees it.
    if props.number(WIA_IPS_FILM_SCAN_MODE).is_ok() {
        props.set(WIA_IPS_FILM_SCAN_MODE, WIA_FILM_COLOR_SLIDE)?;
        ensure!(
            props.number(WIA_IPS_FILM_SCAN_MODE)? == WIA_FILM_COLOR_SLIDE,
            "Cannot disable film inversion"
        );
    } else if is_film {
        let root_props = Props(root.cast()?);
        root_props.set(WIA_IPS_FILM_SCAN_MODE, WIA_FILM_COLOR_SLIDE)?;
        ensure!(
            root_props.number(WIA_IPS_FILM_SCAN_MODE)? == WIA_FILM_COLOR_SLIDE,
            "Cannot disable film inversion"
        );
    }
    props.set(WIA_IPA_DATATYPE, WIA_DATA_COLOR)?;
    f(item, props, name)
}

pub fn probe() -> Result<Capabilities> {
    with_scanner(|_, p, name| {
        let xs = p.choices(WIA_IPS_XRES)?;
        let ys = p.choices(WIA_IPS_YRES)?;
        let resolutions = crate::common_resolutions(&xs, &ys);
        ensure!(
            !resolutions.is_empty(),
            "Driver has no common horizontal and vertical resolution."
        );
        // BMP may restrict depth to 24 even on a driver offering 48-bit TIFF.
        let mut depths = vec![];
        if p.select_rgb(48).is_ok() {
            depths.push(48);
        }
        match p.select_rgb(24) {
            Ok(()) => depths.push(24),
            Err(err) if depths.is_empty() => {
                return Err(
                    err.context("Driver declined both 48-bit TIFF and 24-bit RGB transfers.")
                );
            }
            Err(_) => {}
        }
        Ok(Capabilities {
            backend: crate::capture::Backend::Wia,
            infrared: false,
            name,
            resolutions,
            depths,
        })
    })
}

pub fn scan(job: &Job, progress: Arc<Progress>, path: &Path) -> Result<()> {
    with_scanner(|item, p, _| {
        p.select_rgb(job.bits)?;
        p.set(WIA_IPS_XRES, job.dpi)?;
        p.set(WIA_IPS_YRES, job.dpi)?;
        for (start, extent) in [
            (WIA_IPS_XPOS, WIA_IPS_XEXTENT),
            (WIA_IPS_YPOS, WIA_IPS_YEXTENT),
        ] {
            if let Some(min) = p.choices(start)?.into_iter().min() {
                p.set(start, min)?;
            }
            if let Some(max) = p.choices(extent)?.into_iter().max() {
                p.set(extent, max)?;
            }
        }
        ensure!(
            p.number(WIA_IPS_XRES)? == job.dpi
                && p.number(WIA_IPS_YRES)? == job.dpi
                && p.number(WIA_IPA_DEPTH)? == job.bits
                && p.number(WIA_IPA_DATATYPE)? == WIA_DATA_COLOR,
            "The driver changed the requested resolution or color depth."
        );
        let transfer: IWiaTransfer = item.cast()?;
        let callback: IWiaTransferCallback = Destination {
            path: path.into(),
            progress: progress.clone(),
            started: AtomicBool::new(false),
        }
        .into();
        progress.check()?;
        // SAFETY: both interfaces remain alive throughout synchronous Download.
        let result = unsafe { transfer.Download(0, &callback) };
        progress.check()?;
        result.context("WIA scan failed. Check the holder and close other scanner apps.")?;
        Ok(())
    })
}

#[implement(IWiaTransferCallback)]
struct Destination {
    path: PathBuf,
    progress: Arc<Progress>,
    started: AtomicBool,
}

impl IWiaTransferCallback_Impl for Destination_Impl {
    fn TransferCallback(
        &self,
        _: i32,
        params: *const WiaTransferParams,
    ) -> windows_core::Result<()> {
        if self.progress.cancel.load(Ordering::Relaxed) {
            return Err(Error::from_hresult(S_FALSE));
        }
        // SAFETY: WIA provides a read-only parameter block for this callback.
        if let Some(info) = unsafe { params.as_ref() }
            && info.lMessage as u32 == WIA_TRANSFER_MSG_STATUS
        {
            self.progress
                .percent
                .store(info.lPercentComplete.clamp(0, 99) as u32, Ordering::Relaxed);
        }
        Ok(())
    }

    fn GetNextStream(&self, _: i32, _: &BSTR, _: &BSTR) -> windows_core::Result<IStream> {
        if self.started.swap(true, Ordering::Relaxed)
            || self.progress.cancel.load(Ordering::Relaxed)
        {
            return Err(Error::from_hresult(E_ABORT));
        }
        // SAFETY: the temporary directory is private to this job and stays
        // alive until the transfer has completed and the stream is released.
        let mode = STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
        unsafe { SHCreateStreamOnFileW(&HSTRING::from(self.path.as_path()), mode.0) }
    }
}

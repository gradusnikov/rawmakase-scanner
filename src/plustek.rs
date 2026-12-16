//! Plustek's 64-bit ScanAPI, using the entry points and packed layouts used
//! by QuickScan Plus for the 8300i. No direct USB commands. Do not assume a
//! different version of this private ABI has compatible offsets.
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageBuffer, Luma, Pixel, Rgb};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Mutex;
use windows::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::*,
};
use windows_core::{HSTRING, s};

const DRIVER: &str = r"C:\Program Files (x86)\Plustek\OpticFilm 8300i\ScanApi_x64.dll";
const SHA256: &str = "1cf296a1dfe938bafdebd4b0c60c79ef479d59369df860d8c5052d34b0867bf3";
pub const DPI: &[u32] = &[600, 1200, 2400, 3600, 7200];
static SESSION: Mutex<()> = Mutex::new(());

#[repr(C, packed)]
struct Region {
    source: u32,
    lens: u32,
    mode: u32,
    sample_bits: u16,
    dpi: [u32; 2],
    origin: [f64; 2],
    size: [f64; 2],
    unit: u32,
    alignment: u8,
    reserved: u32,
}

#[repr(C, packed)]
struct Options {
    region: *mut Region,
    flags: u32,
    context: usize,
    callback: usize,
    curves: *mut u16,
    reserved: [u8; 45],
}

const _: () = assert!(size_of::<Region>() == 63 && size_of::<Options>() == 81);

type Simple = unsafe extern "system" fn() -> i32;
#[repr(C)]
struct Api {
    register: unsafe extern "system" fn(*const u16) -> i32,
    unregister: Simple,
    lock: unsafe extern "system" fn(i32) -> i32,
    caps: unsafe extern "system" fn(*mut *const *const u8) -> i32,
    status: usize,
    layout: unsafe extern "system" fn(*mut Region, *mut [u32; 5]) -> i32,
    start: unsafe extern "system" fn(*mut Options) -> i32,
    read: unsafe extern "system" fn(*mut u8, u32, *mut u32) -> i32,
    stop: Simple,
    button: usize,
    ready: Simple,
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference acquired by LoadLibraryExW.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

fn check(code: i32, step: &str) -> Result<()> {
    ensure!(code == 0, "Plustek {step} failed ({code}).");
    Ok(())
}

pub fn installed() -> bool {
    Path::new(DRIVER).is_file()
}

fn session<T>(use_api: impl FnOnce(&Api) -> Result<T>) -> Result<T> {
    let _exclusive = SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Restart the scanner utility."))?;
    let hash = Sha256::digest(std::fs::read(DRIVER)?);
    ensure!(
        format!("{hash:x}") == SHA256,
        "Unrecognized 8300i ScanAPI version."
    );
    // SAFETY: fixed, version-checked Plustek binary in Program Files. Its
    // exported table lives until FreeLibrary, after the last callback.
    let library = Library(unsafe {
        LoadLibraryExW(&HSTRING::from(DRIVER), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?
    });
    let api = unsafe {
        let proc =
            GetProcAddress(library.0, s!("SCANAPI_GetFunctionTable")).context("Missing ScanAPI")?;
        let get: unsafe extern "system" fn() -> *const Api = std::mem::transmute(proc);
        get().as_ref().context("Missing ScanAPI table")?
    };
    // SAFETY: the version is four 16-bit integers. Driver functions are
    // serialized and the guard releases them on all error paths.
    unsafe {
        check((api.register)([1u16, 0, 0, 1].as_ptr()), "connection")?;
    }
    struct Guard<'a>(&'a Api, bool);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            unsafe {
                if self.1 {
                    (self.0.lock)(0);
                }
                (self.0.unregister)();
            }
        }
    }
    let mut guard = Guard(api, false);
    unsafe {
        check((api.lock)(1), "lock")?;
        guard.1 = true;
        check((api.ready)(), "readiness check")?;
    }
    use_api(api)
}

pub struct Features {
    pub infrared: bool,
    pub monochrome: bool,
}

pub fn probe() -> Result<Features> {
    session(|api| {
        let mut sources = std::ptr::null();
        // SAFETY: the table holds five source pointers. Positive film is
        // source 1. Its capability record starts with four 32-bit fields.
        unsafe {
            check((api.caps)(&mut sources), "capabilities")?;
            ensure!(!sources.is_null(), "Missing Plustek capabilities");
            let positive = *sources.add(1);
            ensure!(
                !positive.is_null() && positive.add(12).cast::<u32>().read_unaligned() == 16,
                "No 16-bit positive film source"
            );
            let field = |offset| positive.add(offset).cast::<u32>().read_unaligned();
            Ok(Features {
                infrared: field(4) & 0x20 != 0,
                monochrome: field(0) & 2 != 0 && field(8) == 16,
            })
        }
    })
}

pub fn scan(
    dpi: u32,
    bits: u32,
    infrared: bool,
    mut progress: impl FnMut(u32) -> Result<()>,
) -> Result<(DynamicImage, Option<Vec<u16>>)> {
    ensure!(DPI.contains(&dpi), "Invalid 8300i resolution");
    ensure!(
        bits == 48 || (bits == 16 && !infrared),
        "Unsupported 8300i scan mode"
    );
    session(|api| {
        if bits == 16 {
            let gray = pass::<Luma<u16>>(api, dpi, false, progress)?;
            return Ok((DynamicImage::ImageLuma16(gray), None));
        }
        // The 8300i's QuickScan driver uses separate exposures, IR first.
        // Hold the device lock across both, with identical frame geometry.
        let ir = if infrared {
            let sensor = pass::<Rgb<u16>>(api, dpi, true, |p| progress(p / 2))?;
            // With IR illumination the CCD still returns three rows of
            // samples per line. Keep the central (green) sensor line.
            Some(sensor.pixels().map(|px| px[1]).collect())
        } else {
            None
        };
        let rgb = pass::<Rgb<u16>>(api, dpi, false, |p| {
            progress(if infrared { 50 + p / 2 } else { p })
        })?;
        Ok((DynamicImage::ImageRgb16(rgb), ir))
    })
}

fn pass<P: Pixel<Subpixel = u16>>(
    api: &Api,
    dpi: u32,
    infrared: bool,
    mut progress: impl FnMut(u32) -> Result<()>,
) -> Result<ImageBuffer<P, Vec<u16>>> {
    const IR_LAMP: u32 = 1 << 28;
    let channels = u32::from(P::CHANNEL_COUNT);
    let mode = match channels {
        1 => 1, // ScanAPI grayscale, one 16-bit sample per pixel
        3 => 2, // ScanAPI RGB
        _ => anyhow::bail!("Unsupported scanner pixel layout"),
    };
    // Full 1.44 × 1.00 inch transparency window in 1/300-inch units.
    let mut region = Region {
        source: 1,
        lens: 0,
        mode,
        sample_bits: 16,
        dpi: [dpi; 2],
        origin: [0.; 2],
        size: [432., 300.],
        unit: 0,
        alignment: 2,
        reserved: 0,
    };
    let mut layout = [0; 5];
    // SAFETY: input and output buffers have the exact packed API sizes.
    unsafe {
        check((api.layout)(&mut region, &mut layout), "image layout")?;
    }
    let [width, stride, height, _, _] = layout;
    ensure!(
        width == dpi * 432 / 300 && height == dpi && stride == width * channels * 2,
        "Unexpected layout {layout:?}"
    );
    let row_samples = (width * channels) as usize;
    let mut pixels = vec![0u16; row_samples * height as usize];
    let mut curves: Vec<u16> = (0..3).flat_map(|_| 0..=u16::MAX).collect();
    let mut options = Options {
        region: &mut region,
        flags: 0x4050 | if infrared { IR_LAMP } else { 0 },
        context: 0,
        callback: 0,
        curves: curves.as_mut_ptr(),
        reserved: [0; 45],
    };
    progress(0)?;
    // SAFETY: region, options and three identity curves outlive the scan.
    // The driver receives a byte capacity and returns a count of rows.
    unsafe {
        check((api.start)(&mut options), "start")?;
    }
    struct Stop<'a>(&'a Api);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            unsafe {
                (self.0.stop)();
            }
        }
    }
    let _stop = Stop(api);
    let mut done = 0;
    while done < height {
        let count = (height - done).min(100);
        let mut rows = 0;
        let block = &mut pixels[done as usize * row_samples..][..count as usize * row_samples];
        // SAFETY: the slice spans exactly count * stride bytes.
        let code = unsafe { (api.read)(block.as_mut_ptr().cast(), count * stride, &mut rows) };
        ensure!(
            code == 0 || code == 6,
            "Plustek read failed ({code}) at row {done}/{height}"
        );
        ensure!(
            (1..=count).contains(&rows),
            "Invalid row count {rows} at row {done}/{height}"
        );
        done += rows;
        progress(done * 100 / height)?;
    }
    ImageBuffer::from_raw(width, height, pixels).context("Invalid scanner frame")
}

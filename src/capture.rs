use crate::preview::Preview;
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageBuffer, Rgb};
#[cfg(any(windows, test))]
use image::{ImageDecoder, ImageReader};
use serde::{Deserialize, Serialize};
use std::io::{BufWriter, Write};
#[cfg(any(windows, test))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Format {
    #[serde(alias = "Png")]
    Tiff,
    TiffIr,
    Dng,
    DngIr,
}

impl Format {
    pub fn infrared(self) -> bool {
        matches!(self, Self::TiffIr | Self::DngIr)
    }

    pub fn dng(self) -> bool {
        matches!(self, Self::Dng | Self::DngIr)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Tiff | Self::TiffIr => "tif",
            Self::Dng | Self::DngIr => "dng",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Backend {
    Demo,
    #[cfg(any(windows, target_os = "linux"))]
    DirectUsb,
    #[cfg(windows)]
    Wia,
    #[cfg(all(windows, target_arch = "x86_64"))]
    Plustek,
}

#[derive(Clone, Debug)]
pub struct Capabilities {
    pub infrared: bool,
    pub backend: Backend,
    pub name: String,
    pub resolutions: Vec<u32>,
    pub depths: Vec<u32>,
}

impl Capabilities {
    pub fn direct_usb(&self) -> bool {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.backend == Backend::DirectUsb
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        false
    }

    pub fn supports(&self, format: Format, bits: u32) -> bool {
        if format.dng() {
            #[cfg(windows)]
            if self.backend == Backend::Wia {
                return false;
            }
            if !matches!(bits, 16 | 48) {
                return false;
            }
        }
        self.depths.contains(&bits) && (!format.infrared() || (self.infrared && bits == 48))
    }

    pub fn preview_dpi(&self) -> u32 {
        *self
            .resolutions
            .iter()
            .min_by_key(|v| v.abs_diff(600))
            .unwrap()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    #[default]
    Fast,
    Quality,
    Archive,
}

impl Preset {
    pub fn available(self, dpi: u32) -> bool {
        self != Self::Archive || matches!(dpi, 1200 | 3600)
    }

    pub fn for_scan(self, device: &Capabilities, preview: bool, dpi: u32) -> Self {
        if preview || !device.direct_usb() {
            Self::Fast
        } else if !self.available(dpi) {
            Self::Quality
        } else {
            self
        }
    }
}

#[derive(Clone)]
pub struct Job {
    pub preset: Preset,
    pub dpi: u32,
    pub bits: u32,
    pub backend: Backend,
    pub compress_tiff: bool,
    pub output: Option<(PathBuf, Format)>,
}

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub percent: AtomicU32,
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Scan cancelled.")
    }
}

impl std::error::Error for Cancelled {}

impl Progress {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), Cancelled);
        Ok(())
    }
}

pub struct ResultFrame {
    pub pass_summary: String,
    pub preview: Preview,
    pub size: (u32, u32),
    pub path: Option<PathBuf>,
}

pub fn probe(demo: bool) -> Result<Capabilities> {
    if demo {
        return Ok(Capabilities {
            backend: Backend::Demo,
            infrared: false,
            name: "Demo · simulated film".into(),
            resolutions: vec![600, 1200, 1800, 2400, 3600, 7200],
            depths: vec![24, 48, 16],
        });
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if crate::plustek::installed() {
        return match crate::plustek::probe() {
            Ok(features) => Ok(Capabilities {
                infrared: features.infrared,
                backend: Backend::Plustek,
                name: "Plustek ScanAPI".into(),
                resolutions: crate::plustek::DPI.to_vec(),
                depths: if features.monochrome { vec![48, 16] } else { vec![48] },
            }),
            Err(error) => crate::wia::probe().with_context(|| format!(
                "Plustek ScanAPI failed ({error:#}). Check power and close other scanning apps. WIA also failed"
            )),
        };
    }
    #[cfg(windows)]
    return crate::wia::probe();
    #[cfg(target_os = "linux")]
    return probe_direct();
    #[cfg(not(any(windows, target_os = "linux")))]
    anyhow::bail!("Hardware capture requires Windows or Linux. Select Demo to test the workflow.")
}

#[cfg(any(windows, target_os = "linux"))]
pub fn probe_direct() -> Result<Capabilities> {
    opticfilm8300::probe()?;
    Ok(Capabilities {
        backend: Backend::DirectUsb,
        infrared: true,
        name: if cfg!(windows) {
            "8300i · Microsoft USBScan (alpha)"
        } else {
            "8300i · Linux USB (alpha)"
        }
        .into(),
        resolutions: opticfilm8300::RESOLUTIONS.to_vec(),
        depths: vec![48, 16],
    })
}

#[cfg(any(windows, target_os = "linux"))]
fn direct_image(frame: opticfilm8300::Frame, bits: u32) -> Result<DynamicImage> {
    let rgb = ImageBuffer::<Rgb<u16>, _>::from_raw(frame.width, frame.height, frame.rgb)
        .context("Incomplete 8300i RGB data")?;
    let image = DynamicImage::ImageRgb16(rgb);
    Ok(if bits == 16 {
        DynamicImage::ImageLuma16(image.into_luma16())
    } else {
        image
    })
}

pub fn run(job: &Job, progress: std::sync::Arc<Progress>) -> Result<ResultFrame> {
    let output = if let Some((folder, format)) = &job.output {
        std::fs::create_dir_all(folder).context("Cannot create the scan folder")?;
        Some((
            NamedTempFile::new_in(folder).context("Cannot write in the scan folder")?,
            *format,
        ))
    } else {
        None
    };
    progress.check()?;
    let mut pass_summary = String::new();
    let (frame, profile, ir) = match job.backend {
        Backend::Demo => (
            demo_frame(job),
            match job.bits {
                16 => Some(gray_profile()?),
                48 => Some(linear_profile()?),
                _ => None,
            },
            None::<Vec<u16>>,
        ),
        #[cfg(any(windows, target_os = "linux"))]
        Backend::DirectUsb => {
            let want_ir = output.as_ref().is_some_and(|(_, format)| format.infrared());
            ensure!(
                matches!(job.bits, 16 | 48) && (!want_ir || job.bits == 48),
                "Choose 48-bit RGB for infrared or 16-bit grayscale without infrared."
            );
            use opticfilm8300::ScanMode;
            let quality = match job.preset {
                Preset::Fast => ScanMode::Fast,
                Preset::Quality => ScanMode::Quality,
                Preset::Archive => ScanMode::Archive,
            };
            let (mut raw, report) =
                opticfilm8300::scan_with_quality(job.dpi, want_ir, quality, |percent| {
                    progress.percent.store(percent.min(99), Ordering::Relaxed);
                    progress.check().is_ok()
                })
                .map_err(|error| match error {
                    opticfilm8300::Error::Stopped => anyhow::Error::new(Cancelled),
                    other => anyhow::Error::new(other),
                })?;
            if let Some(repeat) = report.repeat {
                pass_summary.push_str(if repeat.used() {
                    " · 2× RGB"
                } else {
                    " · Repeat skipped"
                });
            }
            if let Some(long) = report.long {
                pass_summary.push_str(if long.used() {
                    " · HDR"
                } else {
                    " · HDR skipped"
                });
            }
            let ir = raw.infrared.take();
            ensure!(!want_ir || ir.is_some(), "Missing infrared pass");
            let profile = if job.bits == 16 {
                gray_profile()?
            } else {
                linear_profile()?
            };
            (direct_image(raw, job.bits)?, Some(profile), ir)
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        Backend::Plustek => {
            let want_ir = output.as_ref().is_some_and(|(_, format)| format.infrared());
            let (image, ir) = crate::plustek::scan(job.dpi, job.bits, want_ir, |percent| {
                progress.percent.store(percent.min(99), Ordering::Relaxed);
                progress.check()
            })?;
            let profile = if job.bits == 16 {
                gray_profile()?
            } else {
                linear_profile()?
            };
            (image, Some(profile), ir)
        }
        #[cfg(windows)]
        Backend::Wia => {
            let scratch = tempfile::tempdir()?;
            let transfer = scratch.path().join("frame.tmp");
            crate::wia::scan(job, progress.clone(), &transfer)?;
            progress.check()?;
            let (frame, profile) = decode(&transfer, job.bits)?;
            (frame, profile, None)
        }
    };
    progress.check()?;
    let size = (frame.width(), frame.height());
    let small = frame.thumbnail(size.0.min(1400), size.1.min(1000));
    let linear = match job.backend {
        Backend::Demo => job.bits != 24,
        #[cfg(any(windows, target_os = "linux"))]
        Backend::DirectUsb => true,
        #[cfg(all(windows, target_arch = "x86_64"))]
        Backend::Plustek => true,
        #[cfg(windows)]
        Backend::Wia => false,
    };
    let preview = Preview::new(small, linear);
    progress.check()?;
    let path = if let Some((mut temp, format)) = output {
        progress.percent.store(100, Ordering::Relaxed);
        write_frame(
            &mut temp,
            format,
            &frame,
            profile,
            job.dpi,
            ir.as_deref(),
            job.compress_tiff,
        )?;
        temp.as_file().sync_all()?;
        progress.check()?;
        Some(publish(temp, job.backend == Backend::Demo, format)?)
    } else {
        None
    };
    Ok(ResultFrame {
        pass_summary,
        preview,
        size,
        path,
    })
}

fn gray_profile() -> Result<Vec<u8>> {
    Ok(moxcms::ColorProfile::new_gray_with_gamma(1.).encode()?)
}

// Approximate the scanner primaries with sRGB. Tag the identity curves so
// RAWmakase doesn't apply a second, nonlinear decoding step to the samples.
fn linear_profile() -> Result<Vec<u8>> {
    use moxcms::{ColorProfile, LocalizableString, ProfileText, ToneReprCurve};
    let mut profile = ColorProfile::new_srgb();
    profile.cicp = None;
    profile.description = Some(ProfileText::Localizable(vec![LocalizableString::new(
        "en".into(),
        "US".into(),
        "Linear RGB (sRGB primaries)".into(),
    )]));
    for channel in [
        &mut profile.red_trc,
        &mut profile.green_trc,
        &mut profile.blue_trc,
    ] {
        *channel = Some(ToneReprCurve::Lut(vec![]));
    }
    Ok(profile.encode()?)
}

#[cfg(any(windows, test))]
fn decode(path: &Path, bits: u32) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1024 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("Unsupported WIA transfer")?;
    let profile = decoder.icc_profile()?;
    let image = DynamicImage::from_decoder(decoder).context("Incomplete or invalid scan")?;
    ensure!(
        matches!(
            (bits, image.color()),
            (48, image::ColorType::Rgb16)
                | (24, image::ColorType::Rgb8)
                | (16, image::ColorType::L16)
        ),
        "Requested {bits} bits per pixel. Driver delivered {:?}. Try another depth.",
        image.color()
    );
    Ok((image, profile))
}

// A fully written frame becomes visible in the roll in one step. Concurrent
// scans never replace each other, even when they finish in the same second.
fn publish(mut temp: NamedTempFile, demo: bool, format: Format) -> Result<PathBuf> {
    let dir = temp.path().parent().unwrap().to_owned();
    let prefix = if demo { "Demo" } else { "Frame" };
    let ext = format.extension();
    for number in 1u32.. {
        let path = dir.join(format!("{prefix}-{number:04}.{ext}"));
        if path.exists() {
            continue;
        }
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => temp = err.file,
            Err(err) => return Err(err.error).context("Could not save frame"),
        }
    }
    anyhow::bail!("No free frame number")
}

fn write_frame(
    file: &mut NamedTempFile,
    format: Format,
    frame: &DynamicImage,
    icc: Option<Vec<u8>>,
    dpi: u32,
    infrared: Option<&[u16]>,
    compress_tiff: bool,
) -> Result<()> {
    use tiff::encoder::{
        Compression, DeflateLevel, Predictor, Rational, TiffEncoder,
        colortype::{Gray16, RGB8, RGB16},
    };
    use tiff::tags::{ResolutionUnit, Tag};
    ensure!(
        infrared.is_some() == format.infrared(),
        "Infrared pass missing or incompatible format"
    );
    if let Some(ir) = infrared {
        ensure!(
            frame.as_rgb16().is_some()
                && ir.len() == frame.width() as usize * frame.height() as usize,
            "Infrared and 48-bit RGB dimensions must match"
        );
    }
    let mut writer = BufWriter::new(file);
    {
        let mut tiff = TiffEncoder::new(&mut writer)?;
        if format.dng() {
            ensure!(
                frame.as_luma16().is_some() || frame.as_rgb16().is_some(),
                "DNG requires 16-bit samples"
            );
        } else if compress_tiff {
            tiff = tiff
                .with_compression(Compression::Deflate(DeflateLevel::Balanced))
                .with_predictor(Predictor::Horizontal);
        }
        macro_rules! page {
            ($ctype:ty, $pixels:expr) => {{
                let mut page = tiff.new_image::<$ctype>(frame.width(), frame.height())?;
                if format.dng() {
                    crate::dng::write_tags(page.encoder(), frame.as_luma16().is_some())?;
                } else if infrared.is_some() {
                    // RAWmakase identifies the HDRi convention by this prefix.
                    // Credit the actual writer and keep our linear ICC profile.
                    page.encoder().write_tag(
                        Tag::Software,
                        "SilverFast HDRi-compatible TIFF by RAWmakase Scanner",
                    )?;
                    page.encoder().write_tag(Tag::NewSubfileType, 0u32)?;
                    page.encoder().write_tag(Tag::Orientation, 1u16)?;
                }
                page.resolution(ResolutionUnit::Inch, Rational { n: dpi, d: 1 });
                if !format.dng()
                    && let Some(profile) = icc
                {
                    page.encoder()
                        .write_tag(Tag::IccProfile, profile.as_slice())?;
                }
                page.write_data($pixels)?;
            }};
        }
        match frame {
            DynamicImage::ImageLuma16(buf) => page!(Gray16, buf.as_raw()),
            DynamicImage::ImageRgb8(buf) => page!(RGB8, buf.as_raw()),
            DynamicImage::ImageRgb16(buf) => page!(RGB16, buf.as_raw()),
            _ => anyhow::bail!("Expected grayscale or RGB samples"),
        }
        if let Some(ir) = infrared {
            if !format.dng() {
                let width = 1472.min((frame.width() / 2).max(1));
                let small = frame.thumbnail(width, width).into_rgb16();
                let mut preview = tiff.new_image::<RGB16>(small.width(), small.height())?;
                preview.encoder().write_tag(Tag::NewSubfileType, 1u32)?;
                preview.resolution(
                    ResolutionUnit::Inch,
                    Rational {
                        n: dpi * small.width(),
                        d: frame.width(),
                    },
                );
                preview.write_data(small.as_raw())?;
            }
            let mut mask = tiff.new_image::<Gray16>(frame.width(), frame.height())?;
            if format.dng() {
                mask.encoder()
                    .write_tag(Tag::NewSubfileType, crate::dng::INFRARED)?;
                mask.encoder()
                    .write_tag(Tag::ImageDescription, "Infrared")?;
                mask.encoder()
                    .write_tag(Tag::Software, crate::dng::SOFTWARE)?;
                mask.encoder().write_tag(Tag::Orientation, 1u16)?;
            } else {
                mask.encoder().write_tag(Tag::NewSubfileType, 4u32)?;
            }
            mask.resolution(ResolutionUnit::Inch, Rational { n: dpi, d: 1 });
            mask.write_data(ir)?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn demo_frame(job: &Job) -> DynamicImage {
    let width = job.dpi * 36 / 25;
    let height = width * 2 / 3;
    let img = ImageBuffer::from_fn(width, height, |x, y| {
        let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
        let shade = if !(0.035..0.965).contains(&u) || !(0.05..0.95).contains(&v) {
            0.96
        } else if (1.5 * (u - 0.69)).powi(2) + (v - 0.34).powi(2) < 0.012 {
            0.08
        } else if v > 0.85 - u * 0.18 + (u * 12.).cos() * 0.035 {
            0.86
        } else if v > 0.39 + (u - 0.28).abs() * 0.67 + (u * 23.).sin() * 0.035 {
            0.72
        } else if v > 0.55 + (u * 9.).sin() * 0.09 {
            0.58
        } else {
            0.48 - v * 0.5
        };
        Rgb([64000., 35500., 18900.].map(|c| (c * shade) as u16))
    });
    let frame = DynamicImage::ImageRgb16(img);
    match job.bits {
        16 => DynamicImage::ImageLuma16(frame.into_luma16()),
        24 => DynamicImage::ImageRgb8(frame.into_rgb8()),
        _ => frame,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn direct_rgb_and_gray_preserve_linear_samples() -> Result<()> {
        let frame = || opticfilm8300::Frame {
            width: 2,
            height: 1,
            rgb: vec![77, 77, 77, 65534, 65534, 65534],
            infrared: None,
        };
        assert_eq!(
            direct_image(frame(), 48)?.into_rgb16().into_raw(),
            frame().rgb
        );
        assert_eq!(
            direct_image(frame(), 16)?.into_luma16().into_raw(),
            [77, 65534]
        );
        Ok(())
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn multi_pass_is_only_for_direct_full_scans() {
        let mut device = probe(true).unwrap();
        let saved = Preset::Archive;
        assert_eq!(saved.for_scan(&device, false, 1200), Preset::Fast);
        device.backend = Backend::DirectUsb;
        assert_eq!(saved.for_scan(&device, true, 1200), Preset::Fast);
        for dpi in opticfilm8300::RESOLUTIONS {
            let expected = if matches!(dpi, 1200 | 3600) {
                Preset::Archive
            } else {
                Preset::Quality
            };
            assert_eq!(saved.for_scan(&device, false, dpi), expected);
        }
    }

    fn demo(dir: &Path) -> Job {
        Job {
            preset: Preset::Fast,
            dpi: 600,
            bits: 48,
            backend: Backend::Demo,
            compress_tiff: false,
            output: Some((dir.to_owned(), Format::Tiff)),
        }
    }

    #[test]
    fn scanapi_profile_is_linear_and_only_preview_gets_display_gamma() -> Result<()> {
        let profile = moxcms::ColorProfile::new_from_slice(&linear_profile()?)?;
        assert!(profile.cicp.is_none());
        for channel in [profile.red_trc, profile.green_trc, profile.blue_trc] {
            assert!(matches!(channel, Some(moxcms::ToneReprCurve::Lut(t)) if t.is_empty()));
        }
        let image = ImageBuffer::from_pixel(1, 1, Rgb([0, 32768, 65535]));
        let preview =
            Preview::new(DynamicImage::ImageRgb16(image), true).render(Default::default());
        assert_eq!(preview.get_pixel(0, 0).0, [0, 188, 255]);
        Ok(())
    }

    #[test]
    fn hdri_tiff_has_one_full_size_mask_after_a_reduced_preview() -> Result<()> {
        use tiff::{
            ColorType,
            decoder::{Decoder, DecodingResult},
            tags::Tag,
        };
        let frame =
            DynamicImage::ImageRgb16(ImageBuffer::from_pixel(32, 20, Rgb([1000, 2000, 3000])));
        let ir: Vec<u16> = (0..640).map(|v| v * 100).collect();
        for compress in [false, true] {
            let mut file = NamedTempFile::new()?;
            assert!(
                write_frame(
                    &mut file,
                    Format::TiffIr,
                    &frame,
                    None,
                    3600,
                    None,
                    compress
                )
                .is_err()
            );
            assert!(
                write_frame(
                    &mut file,
                    Format::TiffIr,
                    &frame,
                    None,
                    3600,
                    Some(&ir[1..]),
                    compress
                )
                .is_err()
            );
            write_frame(
                &mut file,
                Format::TiffIr,
                &frame,
                Some(linear_profile()?),
                3600,
                Some(&ir),
                compress,
            )?;
            let mut pages = Decoder::new(file.reopen()?)?;
            assert_eq!(pages.colortype()?, ColorType::RGB(16));
            assert!(
                pages
                    .get_tag_ascii_string(Tag::Software)?
                    .starts_with("SilverFast HDRi-compatible")
            );
            assert_eq!(pages.get_tag_u32(Tag::NewSubfileType)?, 0);
            let compression = if compress { 8 } else { 1 };
            assert_eq!(pages.get_tag_u32(Tag::Compression)?, compression);
            assert!(
                matches!(pages.read_image()?, DecodingResult::U16(values) if values == *frame.as_rgb16().unwrap().as_raw())
            );
            pages.next_image()?;
            assert_eq!(pages.get_tag_u32(Tag::Compression)?, compression);
            assert_eq!(pages.get_tag_u32(Tag::NewSubfileType)?, 1);
            assert_eq!(pages.colortype()?, ColorType::RGB(16));
            assert_eq!(pages.dimensions()?, (16, 10));
            pages.next_image()?;
            assert_eq!(pages.get_tag_u32(Tag::Compression)?, compression);
            assert_eq!(pages.get_tag_u32(Tag::NewSubfileType)?, 4);
            assert_eq!(pages.get_tag_u32(Tag::PhotometricInterpretation)?, 1);
            assert_eq!(pages.colortype()?, ColorType::Gray(16));
            assert_eq!(pages.dimensions()?, (32, 20));
            assert!(matches!(pages.read_image()?,DecodingResult::U16(values) if values==ir));
            assert!(!pages.more_images());
        }
        Ok(())
    }

    #[test]
    fn tiff_round_trips_exact_rgb_values_and_profiles() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for compress in [false, true] {
            let format = Format::Tiff;
            for bits in [24, 48] {
                let frame = demo_frame(&Job {
                    bits,
                    dpi: 100,
                    ..demo(dir.path())
                });
                let mut temp = NamedTempFile::new_in(dir.path())?;
                let icc = vec![1u8, 2, 3, 5, 6];
                write_frame(
                    &mut temp,
                    format,
                    &frame,
                    Some(icc.clone()),
                    100,
                    None,
                    compress,
                )?;
                let file = publish(temp, false, format)?;
                let (read, profile) = decode(&file, bits)?;
                assert_eq!(profile, Some(icc));
                assert_eq!(read.as_bytes(), frame.as_bytes());
                assert!(decode(&file, 72 - bits).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn monochrome_keeps_one_linear_channel_in_tiff() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut job = Job {
            bits: 16,
            output: None,
            ..demo(dir.path())
        };
        let samples = demo_frame(&job);
        let preview = run(&job, Arc::default())?;
        assert!(preview.path.is_none());
        let pixels = preview.preview.render(Default::default());
        assert!(pixels.pixels().all(|p| p[0] == p[1] && p[1] == p[2]));
        for compress in [false, true] {
            job.compress_tiff = compress;
            job.output = Some((dir.path().to_owned(), Format::Tiff));
            let frame = run(&job, Arc::default())?;
            assert_eq!(frame.preview.render(Default::default()), pixels);
            let path = frame.path.unwrap();
            let (decoded, icc) = decode(&path, 16)?;
            assert_eq!(decoded.color(), image::ColorType::L16);
            assert_eq!(decoded.as_bytes(), samples.as_bytes());
            let profile = moxcms::ColorProfile::new_from_slice(&icc.unwrap())?;
            assert_eq!(profile.color_space, moxcms::DataColorSpace::Gray);
            assert!(profile.gray_trc.is_some());
            let mut pages = tiff::decoder::Decoder::new(std::fs::File::open(path)?)?;
            assert_eq!(pages.get_tag_u32(tiff::tags::Tag::SamplesPerPixel)?, 1);
            assert!(!pages.more_images());
        }
        Ok(())
    }

    #[test]
    fn preview_and_cancel_leave_no_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let progress = Arc::new(Progress::default());
        let mut job = demo(dir.path());
        job.output = None;
        assert!(run(&job, progress.clone())?.path.is_none());
        progress.cancel.store(true, Ordering::Relaxed);
        assert!(run(&demo(dir.path()), progress).is_err());
        assert_eq!(dir.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn format_availability_and_old_preferences() -> Result<()> {
        assert_eq!(serde_json::from_str::<Format>(r#""Png""#)?, Format::Tiff);
        let mut device = probe(true)?;
        assert!(!device.supports(Format::Dng, 24));
        assert!(device.supports(Format::Dng, 16));
        assert!(!device.supports(Format::DngIr, 48));
        device.infrared = true;
        assert!(device.supports(Format::DngIr, 48));
        assert!(!device.supports(Format::DngIr, 16));
        Ok(())
    }

    #[test]
    fn dng_retains_all_raw_samples_and_separates_infrared() -> Result<()> {
        use tiff::{
            decoder::{Decoder, DecodingResult},
            tags::Tag,
        };
        let dir = tempfile::tempdir()?;
        let folder = std::env::var_os("SCANNER_TEST_OUTPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.path().to_owned());
        std::fs::create_dir_all(&folder)?;
        for (format, bits) in [(Format::Dng, 16), (Format::Dng, 48), (Format::DngIr, 48)] {
            let job = Job {
                bits,
                ..demo(&folder)
            };
            let frame = demo_frame(&job);
            let ir = format.infrared().then(|| {
                (0..frame.width() * frame.height())
                    .map(|i| i as u16)
                    .collect::<Vec<_>>()
            });
            let mut file = NamedTempFile::new_in(&folder)?;
            if format.infrared() {
                assert!(write_frame(&mut file, format, &frame, None, 600, None, true).is_err());
            }
            write_frame(&mut file, format, &frame, None, 600, ir.as_deref(), true)?;
            let path = publish(file, true, format)?;
            assert_eq!(path.extension().unwrap(), "dng");
            // The TIFF decoder cannot render LinearRaw. Check that tag directly,
            // then reinterpret the in-memory copy as ordinary grayscale or RGB.
            let mut data = std::fs::read(path)?;
            let offset = u32::from_ne_bytes(data[4..8].try_into()?) as usize;
            let count = u16::from_ne_bytes(data[offset..offset + 2].try_into()?) as usize;
            let entry = data[offset + 2..]
                .as_chunks_mut::<12>()
                .0
                .iter_mut()
                .take(count)
                .find(|e| e[..2] == 262u16.to_ne_bytes())
                .unwrap();
            assert_eq!(entry[8..10], 34892u16.to_ne_bytes());
            entry[8..10].copy_from_slice(&if bits == 16 { 1u16 } else { 2u16 }.to_ne_bytes());
            let mut pages = Decoder::new(std::io::Cursor::new(data))?;
            assert_eq!(pages.get_tag_u32_vec(Tag::Unknown(50706))?, [1, 4, 0, 0]);
            assert_eq!(pages.get_tag_u32(Tag::Compression)?, 1);
            assert_eq!(pages.get_tag_u32(Tag::SamplesPerPixel)?, bits / 16);
            assert_eq!(
                pages.get_tag_ascii_string(Tag::Software)?,
                crate::dng::SOFTWARE
            );
            let expected = frame
                .as_luma16()
                .map(|b| b.as_raw())
                .unwrap_or_else(|| frame.as_rgb16().unwrap().as_raw());
            assert!(matches!(pages.read_image()?,DecodingResult::U16(values) if &values==expected));
            if let Some(ir) = ir {
                pages.next_image()?;
                assert_eq!(
                    pages.get_tag_u32(Tag::NewSubfileType)?,
                    crate::dng::INFRARED
                );
                assert_eq!(
                    pages.get_tag_ascii_string(Tag::ImageDescription)?,
                    "Infrared"
                );
                assert_eq!(
                    pages.get_tag_ascii_string(Tag::Software)?,
                    crate::dng::SOFTWARE
                );
                assert_eq!(pages.get_tag_u32(Tag::PhotometricInterpretation)?, 1);
                assert_eq!(pages.dimensions()?, (frame.width(), frame.height()));
                assert!(matches!(pages.read_image()?,DecodingResult::U16(values) if values==ir));
            }
            assert!(!pages.more_images());
        }
        Ok(())
    }

    #[test]
    fn full_size_ir_fixtures() -> Result<()> {
        let Some(folder) = std::env::var_os("SCANNER_FULL_SIZE_OUTPUT") else {
            return Ok(());
        };
        let folder = PathBuf::from(folder);
        std::fs::create_dir_all(&folder)?;
        let frame = demo_frame(&Job {
            dpi: 3600,
            ..demo(&folder)
        });
        let ir = (0..frame.width() * frame.height())
            .map(|i| i as u16)
            .collect::<Vec<_>>();
        for format in [Format::DngIr, Format::TiffIr] {
            let mut file = NamedTempFile::new_in(&folder)?;
            write_frame(
                &mut file,
                format,
                &frame,
                Some(linear_profile()?),
                3600,
                Some(&ir),
                true,
            )?;
            publish(file, true, format)?;
        }
        Ok(())
    }

    #[test]
    fn completed_frames_are_unique_and_usable_by_rawmakase() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = std::env::var_os("SCANNER_TEST_OUTPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.path().into());
        let mut job = demo(&folder);
        let mut paths = Vec::new();
        for compress in [false, true] {
            let format = Format::Tiff;
            job.compress_tiff = compress;
            job.output = Some((folder.clone(), format));
            let path = run(&job, Arc::default())?.path.unwrap();
            assert!(path.exists() && !paths.contains(&path));
            assert_eq!(decode(&path, 48)?.0.width(), 864);
            paths.push(path);
        }
        Ok(())
    }
}

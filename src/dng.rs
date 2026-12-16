//! Uncompressed, interleaved LinearRaw. The full image is IFD0.
//! An optional second directory carries the original IR pass.
use std::io::{Seek, Write};
use tiff::encoder::{DirectoryEncoder, Rational, SRational, TiffKindStandard};
use tiff::tags::Tag;

pub const SOFTWARE: &str = "RAWmakase Scanner";
// DNG assigns 4 to transparency. Use a private subtype plus an explicit label.
pub const INFRARED: u32 = 0x8000_0000;

pub fn write_tags<W: Write + Seek>(
    dir: &mut DirectoryEncoder<'_, W, TiffKindStandard>,
    monochrome: bool,
) -> tiff::TiffResult<()> {
    dir.write_tag(Tag::NewSubfileType, 0u32)?;
    dir.write_tag(Tag::PhotometricInterpretation, 34892u16)?;
    dir.write_tag(Tag::Orientation, 1u16)?;
    dir.write_tag(Tag::PlanarConfiguration, 1u16)?;
    dir.write_tag(Tag::Make, "Plustek")?;
    dir.write_tag(Tag::Model, "OpticFilm 8300i")?;
    dir.write_tag(Tag::Software, SOFTWARE)?;
    dir.write_tag(Tag::Unknown(50706), &[1u8, 4, 0, 0][..])?; // DNGVersion
    dir.write_tag(Tag::Unknown(50707), &[1u8, 1, 0, 0][..])?; // DNGBackwardVersion
    dir.write_tag(Tag::Unknown(50708), "Plustek OpticFilm 8300i")?;
    let channels = if monochrome { 1 } else { 3 };
    dir.write_tag(Tag::Unknown(50717), &[65535u32; 3][..channels])?; // WhiteLevel
    if !monochrome {
        // XYZ D65 to linear sRGB, matching the TIFF profile assumption.
        // This is a working approximation, not a measured scanner profile.
        let matrix = [
            32404542, -15371385, -4985314, -9692660, 18760108, 415560, 556434, -2040259, 10572252,
        ]
        .map(|n| SRational { n, d: 10_000_000 });
        let neutral = [1; 3].map(|n| Rational { n, d: 1 });
        dir.write_tag(Tag::Unknown(50721), &matrix[..])?; // ColorMatrix1
        dir.write_tag(Tag::Unknown(50728), &neutral[..])?; // AsShotNeutral
        dir.write_tag(Tag::Unknown(50778), 21u16)?; // CalibrationIlluminant1, D65
    }
    Ok(())
}

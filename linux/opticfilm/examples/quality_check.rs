// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware diagnostic. Acquires one frame, reports metrics, saves no film data.
use opticfilm8300::{ScanMode, scan_with_quality};
use std::time::Instant;

fn main() -> opticfilm8300::Result<()> {
    let quality = match std::env::args().nth(1).as_deref() {
        Some("--quality") => ScanMode::Quality,
        Some("--archive") => ScanMode::Archive,
        _ => {
            println!("Use --quality or --archive to start a 1200 dpi scan.");
            return Ok(());
        }
    };
    println!("1200 dpi {quality:?}. Leave the holder in place until parked.");
    let start = Instant::now();
    let mut next = 0;
    let (frame, report) = scan_with_quality(1200, false, quality, |p| {
        if p >= next {
            println!("{p}%  {:.1}s", start.elapsed().as_secs_f32());
            next = p + 10;
        }
        true
    })?;
    println!(
        "Parked. {} x {} in {:.1}s. {report:.3?}",
        frame.width,
        frame.height,
        start.elapsed().as_secs_f32()
    );
    Ok(())
}

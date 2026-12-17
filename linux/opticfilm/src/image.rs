// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted for RAWmakase Scanner, 2026-12-17. See ../NOTICE for sources.
//! Correct the GL128 line offsets before horizontally mirroring. RGB and
//! infrared use exactly the same sampling coordinates and output dimensions.
use crate::tables::Mode;

impl Mode {
    fn shift(self, channel: u32) -> u32 {
        (channel * 24 * self.dpi + 3600) / 7200
    }

    pub fn height(self) -> u32 {
        // Keep the same nominal 1-inch height as ScanAPI where the sensor
        // has enough rows. Never synthesize rows beyond the measured travel.
        self.dpi
            .min(self.rows - self.shift(2) - self.stagger.ceil() as u32)
    }
}

// Smooth the IR white reference across ~5% of the width to avoid baking
// narrow defects in the reference strip into the dust map.
fn illumination(white: &[u32]) -> Vec<f32> {
    let radius = white.len() / 40;
    let profile: Vec<f32> = (0..white.len())
        .map(|x| {
            let first = x.saturating_sub(radius);
            let last = (x + radius + 1).min(white.len());
            (white[first..last].iter().sum::<u32>() as f32 / (last - first) as f32).max(1.)
        })
        .collect();
    let mean = profile.iter().sum::<f32>() / profile.len() as f32;
    profile.iter().map(|&v| mean / v).collect()
}

pub fn assemble(mode: Mode, raw: &[u8], white: Option<&[u32]>) -> Vec<u16> {
    let width = mode.width() as usize;
    let height = mode.height() as usize;
    let flat = white.map(illumination);
    let mut out = Vec::with_capacity(width * height * if flat.is_some() { 1 } else { 3 });
    let shifts = [0, 1, 2].map(|c| mode.shift(c) as usize);
    for y in 0..height {
        for x in (0..width).rev() {
            let skew = if x % 2 == 0 { mode.stagger } else { 0. };
            let mut sum = 0u32;
            for (c, offset) in shifts.iter().enumerate() {
                let pos = ((y + *offset + skew as usize) * width + x) * 6 + 2 * c;
                let sample = |i: usize| u16::from_le_bytes([raw[i], raw[i + 1]]);
                let mut value = sample(pos);
                if skew.fract() != 0. {
                    let next = sample(pos + width * 6);
                    value =
                        (value as f32 + (next as f32 - value as f32) * skew.fract()).round() as u16;
                }
                if let Some(scale) = &flat {
                    sum += (value as f32 * scale[x]).round().min(65535.) as u32;
                } else {
                    out.push(value)
                }
            }
            if flat.is_some() {
                out.push(((sum + 1) / 3) as u16)
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_and_ir_sample_the_same_mirrored_coordinates() {
        for dpi in [600, 1200, 2400, 3600, 7200] {
            let mut mode = Mode::new(dpi).unwrap();
            // Just two output rows and the sensor margins.
            mode.rows = mode.shift(2) + mode.stagger.ceil() as u32 + 2;
            let w = mode.width();
            let mut raw = Vec::new();
            for y in 0..mode.rows {
                for x in 0..w {
                    for channel in 0..3 {
                        let value = x + y * 100 + 1000 * channel;
                        raw.extend_from_slice(&(value as u16).to_le_bytes());
                    }
                }
            }
            let rgb = assemble(mode, &raw, None);
            let white = vec![24000; w as usize];
            let ir = assemble(mode, &raw, Some(&white));
            let dy = dpi / 300;
            let step = (1000 + 100 * dy) as u16;
            let first = (w - 1) as u16;
            let second = first - 1 + (mode.stagger * 100.).round() as u16;
            assert_eq!(rgb.len(), 6 * w as usize);
            assert_eq!(ir.len(), 2 * w as usize);
            assert_eq!(
                &rgb[..6],
                &[
                    first,
                    first + step,
                    first + 2 * step,
                    second,
                    second + step,
                    second + 2 * step
                ]
            );
            assert_eq!(&ir[..2], &[first + step, second + step]);
            assert_eq!(ir[w as usize], first + step + 100);
        }
    }
}

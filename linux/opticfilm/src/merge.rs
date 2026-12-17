// SPDX-License-Identifier: GPL-3.0-or-later
//! Align repeated CCD reads in linear light. The first read defines the
//! geometry and intensity scale, including for the independent IR plane.
use crate::{Frame, Result, check, tables::AFE_GAIN_MAX};

#[derive(Debug, Default)]
pub struct MergeReport {
    pub shift: [f32; 2],
    pub correlation: f32,
    pub response: [f32; 3],
    /// Fraction of samples receiving a contribution, by channel.
    pub coverage: [f32; 3],
}

impl MergeReport {
    pub fn used(&self) -> bool {
        self.coverage.iter().any(|&v| v > 0.)
    }
}

// Sparse inner grid, ignoring holder edges and perforations.
fn grid(w: usize, h: usize) -> impl Iterator<Item = usize> {
    let (mx, my) = ((w / 12).max(16), (h / 12).max(16));
    let stride = (h / 100).max(1);
    (my..h - my)
        .step_by(stride)
        .flat_map(move |y| (mx..w - mx).step_by(stride).map(move |x| (y * w + x) * 3))
}

pub fn film_gains(frame: &Frame) -> [f32; 3] {
    let mut peaks = [0.; 3];
    for c in 0..3 {
        let mut values: Vec<_> = grid(frame.width as usize, frame.height as usize)
            .map(|i| frame.rgb[i + c])
            .collect();
        let k = values.len() * 995 / 1000;
        peaks[c] = *values.select_nth_unstable(k).1 as f32;
    }
    let target = peaks.into_iter().fold(0., f32::max).min(45000.);
    peaks.map(|p| {
        if p < 512. {
            1.
        } else {
            (target / p).clamp(1., 2.)
        }
    })
}

pub fn gain_codes(codes: [u16; 3], boost: [f32; 3]) -> [u16; 3] {
    // Invert gain = 75.6 / (75.6 - code), rounding towards less gain.
    [0, 1, 2].map(|c| {
        let code = 75.6 - (75.6 - codes[c] as f32) / boost[c].clamp(1., 2.);
        (code as u16).clamp(codes[c], AFE_GAIN_MAX)
    })
}

// Correlate local differences to avoid locking onto the film's broad
// brightness gradient. Exclude clipped pairs, cap outlier influence.
fn register(frame: &Frame, extra: &[u16], expected: [f32; 3]) -> MergeReport {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut edges = Vec::new();
    for i in grid(w, h) {
        for c in 0..3 {
            for step in [6, 6 * w] {
                let a = frame.rgb[i + c] as f32;
                let b = frame.rgb[i + c + step] as f32;
                if a.max(b) * expected[c] < 61000. && (a - b).abs() > 80. {
                    edges.push((i + c, step, (a - b).clamp(-3000., 3000.), expected[c]));
                }
            }
        }
    }
    let score = |x: isize, y: isize| {
        let offset = 3 * (y * w as isize + x);
        let (mut aa, mut ab, mut bb, mut count) = (0., 0., 0., 0);
        for &(i, step, a, scale) in &edges {
            let j = i.wrapping_add_signed(offset);
            if extra[j].max(extra[j + step]) >= 62000 {
                continue;
            }
            let b = ((extra[j] as f32 - extra[j + step] as f32) / scale).clamp(-3000., 3000.);
            aa += a * a;
            ab += a * b;
            bb += b * b;
            count += 1;
        }
        if count < 128 || count * 3 < edges.len() {
            return 0.;
        }
        ab / (aa * bb).sqrt().max(1.)
    };
    let (mut dx, mut dy, mut best) = (0, 0, 0.);
    let mut scores = Vec::new();
    for y in -10..=10 {
        for x in -2..=2 {
            let s = score(x, y);
            scores.push((x, y, s));
            if s > best {
                (dx, dy, best) = (x, y, s);
            }
        }
    }
    let mut report = MergeReport {
        correlation: best,
        ..Default::default()
    };
    if best < 0.45
        || dx.abs() == 2
        || dy.abs() == 10
        || scores
            .iter()
            .any(|&(x, y, s)| ((x - dx).abs() > 1 || (y - dy).abs() > 1) && s > best * 0.98)
    {
        return report;
    }
    let refine = |l: f32, r: f32| {
        let d = 0.5 * (r - l) / (2. * best - r - l).max(0.00001);
        if d.abs() < 0.05 {
            0.
        } else {
            d.clamp(-0.5, 0.5)
        }
    };
    report.shift = [
        dx as f32 + refine(score(dx - 1, dy), score(dx + 1, dy)),
        dy as f32 + refine(score(dx, dy - 1), score(dx, dy + 1)),
    ];
    for c in 0..3 {
        let mut ratios = Vec::new();
        for i in grid(w, h) {
            let a = frame.rgb[i + c];
            let j = (i + c).wrapping_add_signed((dy * w as isize + dx) * 3);
            let b = extra[j];
            if (800..55000).contains(&a) && (800..55000).contains(&b) {
                ratios.push((b as f32 / a as f32, a as u64, b as u64));
            }
        }
        if ratios.len() >= 100 {
            let mid = ratios.len() / 2;
            let median = ratios
                .select_nth_unstable_by(mid, |a, b| a.0.total_cmp(&b.0))
                .1
                .0;
            let (mut count, mut base, mut other) = (0, 0, 0);
            for (ratio, a, b) in ratios {
                if (ratio / median - 1.).abs() < 0.1 {
                    count += 1;
                    base += a;
                    other += b;
                }
            }
            let response = other as f32 / base as f32;
            if count > mid && (0.75..=1.25).contains(&(response / expected[c])) {
                report.response[c] = response;
            }
        }
    }
    report
}

pub fn blend(
    frame: &mut Frame,
    extra: &[u16],
    expected: [f32; 3],
    mut keep: impl FnMut() -> bool,
) -> Result<MergeReport> {
    check(keep())?;
    let mut report = register(frame, extra, expected);
    if report.response == [0.; 3] {
        return Ok(report);
    }
    let [dx, dy] = report.shift;
    let [fx, fy] = [dx - dx.floor(), dy - dy.floor()];
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut used = [0usize; 3];
    for y in 0..h {
        if y % 32 == 0 {
            check(keep())?;
        }
        let sy = y.wrapping_add_signed(dy.floor() as isize);
        if sy >= h - 1 {
            continue;
        }
        for x in 0..w {
            let sx = x.wrapping_add_signed(dx.floor() as isize);
            if sx >= w - 1 {
                continue;
            }
            for c in 0..3 {
                let scale = report.response[c];
                if scale == 0. {
                    continue;
                }
                let i = (sy * w + sx) * 3 + c;
                let p = extra[i] as f32;
                let q = extra[i + 3] as f32;
                let r = extra[i + 3 * w] as f32;
                let s = extra[i + 3 * w + 3] as f32;
                let peak = p.max(q).max(r).max(s);
                if peak >= 61000. {
                    continue;
                }
                let v = ((p + (q - p) * fx) * (1. - fy) + (r + (s - r) * fx) * fy) / scale;
                let out = &mut frame.rgb[(y * w + x) * 3 + c];
                let a = *out as f32;
                let agreement = (2. - (v - a).abs() / (180. + a * 0.035)).clamp(0., 1.);
                let headroom = ((61000. - peak) / 13000.).clamp(0., 1.);
                let weight = agreement * headroom * (if expected[c] > 2.5 { 0.75 } else { 0.5 });
                if weight > 0. {
                    *out = (a + (v - a) * weight).round() as u16;
                    used[c] += 1;
                }
            }
        }
    }
    report.coverage = used.map(|n| n as f32 / (w * h) as f32);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame() -> Frame {
        let mut rgb = Vec::new();
        for y in 0..180 {
            for x in 0..240 {
                let v = if x > 170 {
                    48000
                } else {
                    2000 + ((x * 313 + y * 917 + x * y * 7) % 10000)
                };
                rgb.extend([v as u16, (v / 2) as u16, (v / 3) as u16]);
            }
        }
        Frame {
            width: 240,
            height: 180,
            rgb,
            infrared: Some(vec![93; 240 * 180]),
        }
    }
    #[test]
    fn bounded_analog_boost() {
        let gains = film_gains(&frame());
        assert_eq!(gains, [1., 1.875, 2.]);
        assert_eq!(gain_codes([42, 32, 63], gains), [42, 52, 63]);
    }
    #[test]
    fn registration_preserves_clipped_regions_and_reduces_error() {
        let mut f = frame();
        let original = f.rgb.clone();
        let mut long: Vec<_> = original.iter().map(|v| v.saturating_mul(4)).collect();
        long.rotate_right(3 * 240 * 3);
        for (i, p) in f.rgb.iter_mut().enumerate() {
            *p = if i % 2 == 0 { *p + 60 } else { *p - 60 };
        }
        let report = blend(&mut f, &long, [4.; 3], || true).unwrap();
        assert!(report.used(), "{report:?}");
        assert_eq!(report.shift, [0., 3.]);
        assert_eq!(f.rgb[200 * 3], 48060);
        let mae = f
            .rgb
            .iter()
            .zip(original)
            .map(|(a, b)| a.abs_diff(b) as u32)
            .sum::<u32>()
            / f.rgb.len() as u32;
        assert!(mae < 35, "{mae} {report:?}");
        assert_eq!(f.infrared.unwrap(), vec![93; 240 * 180]);
    }
    #[test]
    fn rejects_unrelated_or_featureless_frames() {
        let mut f = frame();
        let original = f.rgb.clone();
        let mut extra = original.clone();
        extra.reverse();
        assert!(!blend(&mut f, &extra, [1.; 3], || true).unwrap().used());
        extra.fill(3100);
        assert!(!blend(&mut f, &extra, [1.; 3], || true).unwrap().used());
        assert_eq!(f.rgb, original);
    }
}

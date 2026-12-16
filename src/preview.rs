//! Display-only transforms of the small visible-light frame. Always render from
//! the original thumbnail, so a change of view never compounds previous edits.
use image::{DynamicImage, ImageBuffer, Rgb, RgbImage};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub invert: bool,
    pub auto_levels: bool,
}

pub struct Preview {
    pixels: ImageBuffer<Rgb<u16>, Vec<u16>>,
    linear: bool,
}

fn display(value: f32, linear: bool) -> f32 {
    if !linear {
        value
    } else if value <= 0.0031308 {
        12.92 * value
    } else {
        1.055 * value.powf(1. / 2.4) - 0.055
    }
}

impl Preview {
    pub fn new(small: DynamicImage, linear: bool) -> Self {
        Self {
            pixels: small.into_rgb16(),
            linear,
        }
    }

    pub fn render(&self, view: View) -> RgbImage {
        let levels = view.auto_levels.then(|| self.levels()).flatten();
        // One lookup per channel per pixel, even for the density curve.
        let table: Vec<[u8; 3]> = (0..=u16::MAX)
            .map(|sample| {
                let v = sample as f32;
                let rgb = if let Some((ends, balance)) = levels {
                    ends.map(|[lo, hi]| {
                        if view.invert {
                            let d = density(v, lo, hi);
                            d / (d + balance * (1. - d))
                        } else {
                            display(((v - lo) / (hi - lo)).clamp(0., 1.), self.linear)
                        }
                    })
                } else {
                    let x = display(v / 65535., self.linear);
                    [if view.invert { 1. - x } else { x }; 3]
                };
                rgb.map(|x| (255. * x).round() as u8)
            })
            .collect();

        ImageBuffer::from_fn(self.pixels.width(), self.pixels.height(), |x, y| {
            let p = self.pixels.get_pixel(x, y);
            Rgb(std::array::from_fn(|c| table[p[c] as usize][c]))
        })
    }

    // Ignore the outer 5% (holder and film edges) and trim the most
    // extreme 0.2% at either end of each channel (dust and pinholes).
    fn levels(&self) -> Option<([[f32; 2]; 3], f32)> {
        let (w, h) = self.pixels.dimensions();
        let mut hist = vec![[0u32; 3]; 65536];
        let mut count = 0u32;
        for y in h / 20..h - h / 20 {
            for x in w / 20..w - w / 20 {
                let p = self.pixels.get_pixel(x, y);
                for c in 0..3 {
                    hist[p[c] as usize][c] += 1;
                }
                count += 1;
            }
        }
        if count < 32 {
            return None;
        }
        let mut ends = [[0.; 2]; 3];
        let mut mid = 0.;
        for c in 0..3 {
            let percentile = |rank| {
                let mut sum = 0;
                hist.iter()
                    .position(|bins| {
                        sum += bins[c];
                        sum > rank
                    })
                    .unwrap() as f32
            };
            let trim = count / 500;
            let lo = percentile(trim);
            let hi = percentile(count - 1 - trim);
            // Do not turn noise on a flat frame into a strong colour cast.
            if hi - lo < (hi * 0.025).max(64.) {
                return None;
            }
            ends[c] = [lo, hi];
            mid += density(percentile(count / 2), lo, hi) / 3.;
        }
        // Keep one midtone adjustment across the three film layers.
        // Bound its strength for unusually dark or light scenes.
        let mid = mid.clamp(0.35, 0.75);
        let balance = mid / (1. - mid);
        Some((ends, balance))
    }
}

// Film density is logarithmic in transmitted light. Normalising each layer
// separately compensates for the orange base of colour negative film.
fn density(value: f32, lo: f32, hi: f32) -> f32 {
    ((hi / value.max(1.)).ln() / (hi / lo.max(1.)).ln()).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;
    const POSITIVE: View = View {
        invert: true,
        auto_levels: true,
    };

    #[test]
    fn both_controls_are_reversible_and_have_independent_effects() {
        let image = ImageBuffer::from_fn(256, 8, |x, _| Rgb([40 + x as u8 / 2, 80, 120]));
        let view = Preview::new(DynamicImage::ImageRgb8(image.clone()), false);
        assert_eq!(view.render(View::default()), image);
        let inverted = view.render(View {
            invert: true,
            auto_levels: false,
        });
        for (src, out) in image.pixels().zip(inverted.pixels()) {
            assert_eq!(out.0, src.0.map(|v| 255 - v));
        }
        // A flat channel cannot be reliably stretched.
        assert_eq!(view.render(POSITIVE), inverted);
        assert_eq!(view.render(View::default()), image);
    }

    #[test]
    fn auto_levels_neutralises_a_mask_and_excludes_the_holder() {
        let frame = ImageBuffer::from_fn(200, 100, |x, y| {
            if !(10..190).contains(&x) || !(5..95).contains(&y) {
                return Rgb([0; 3]);
            }
            if y == 5 && x == 10 {
                return Rgb([65535; 3]);
            }
            let v = 1000 + (x as u16 - 10) * 35;
            Rgb([6 * v, 3 * v, v])
        });
        let preview = Preview::new(DynamicImage::ImageRgb16(frame), true);
        let positive = preview.render(POSITIVE);
        assert_eq!(positive.get_pixel(10, 10).0, [255; 3]);
        assert_eq!(positive.get_pixel(189, 10).0, [0; 3]);
        for x in 10..189 {
            let [r, g, b] = positive.get_pixel(x, 10).0;
            assert!(r.abs_diff(g) <= 1 && r.abs_diff(b) <= 1);
            assert!(r >= positive.get_pixel(x + 1, 10)[0]);
        }
        let slide = preview.render(View {
            invert: false,
            auto_levels: true,
        });
        assert_eq!(slide.get_pixel(10, 10).0, [0; 3]);
        assert_eq!(slide.get_pixel(189, 10).0, [255; 3]);
        assert_eq!(positive, preview.render(POSITIVE));
    }

    #[test]
    fn monochrome_stays_neutral_and_flat_frames_do_not_amplify_noise() {
        let mono = ImageBuffer::from_fn(100, 10, |x, _| image::Luma([1000u16 + 20 * x as u16]));
        let positive = Preview::new(DynamicImage::ImageLuma16(mono), true).render(POSITIVE);
        assert!(positive.pixels().all(|p| p[0] == p[1] && p[1] == p[2]));
        assert!(positive.get_pixel(15, 5)[0] > positive.get_pixel(85, 5)[0]);
        for v in [0u16, 15000, 65534] {
            let flat = ImageBuffer::from_fn(100, 10, |x, _| Rgb([v + (x % 2) as u16; 3]));
            let preview = Preview::new(DynamicImage::ImageRgb16(flat), true);
            assert_eq!(
                preview.render(POSITIVE),
                preview.render(View {
                    invert: true,
                    auto_levels: false
                })
            );
        }
    }
}

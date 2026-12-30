//! Independent implementation of BLOOMIN8's default Gaussian curve and Natural color mode.

use image::RgbImage;

pub(super) struct Curve([u8; 256]);

impl Curve {
    pub(super) fn apply(&self, photo: &mut RgbImage) {
        for channel in photo.iter_mut() {
            *channel = self.0[usize::from(*channel)];
        }
    }
}

/// Judge the whole photo before cropping. The tiles select one curve, not local corrections.
pub(super) fn analyze(photo: &RgbImage) -> Option<Curve> {
    let (brightness, tiles) = sample(photo);
    let center = (tiles[1][1] + tiles[1][2] + tiles[2][1] + tiles[2][2]) / 4.0;
    let all = tiles.as_flattened();
    let mean = all.iter().sum::<f64>() / 16.0;
    let darkest = all.iter().copied().fold(0.0, f64::max);
    let darkness = 0.3 * mean + 0.3 * darkest + 0.4 * center;
    if brightness > 0.75 || darkness < 0.12 {
        return None;
    }

    let fraction = ((darkness - 0.12) / 0.48).clamp(0.0, 1.0);
    let strength = ((0.2 + (1.1 - 0.2) * fraction) * 100.0).round() / 100.0;
    let mut peak: f64 = if center > 0.2 {
        0.10
    } else if darkest > 0.3 {
        0.13
    } else if mean > 0.15 {
        0.16
    } else {
        0.18
    };
    if brightness < 0.4 {
        peak = (peak - 0.03).max(0.08);
    } else if brightness > 0.6 {
        peak = (peak + 0.03).min(0.22);
    }

    // Concentrated shadows need a narrower lift than widespread darkness.
    let mut width: f64 = if darkest - mean > 0.15 {
        0.08
    } else if darkest - mean > 0.08 {
        0.11
    } else {
        0.14
    };
    if all.iter().filter(|&&score| score > 0.15).count() > 8 {
        width = (width + 0.04).min(0.18);
    }

    Some(Curve(gaussian_curve(strength, peak, width)))
}

/// Sample the top-left of each cell in a 256×256 grid, without allocating a resized image.
fn sample(photo: &RgbImage) -> (f64, [[f64; 4]; 4]) {
    const SIZE: u32 = 256;
    const TILE: u32 = SIZE / 4;
    let mut light = 0.0;
    let mut tile = |left: u32, top: u32| {
        let mut darkness = 0.0;
        for y in top..top + TILE {
            let y = y * photo.height() / SIZE;
            for x in left..left + TILE {
                let x = x * photo.width() / SIZE;
                let [r, g, b] = photo.get_pixel(x, y).0.map(|c| f64::from(c) / 255.0);
                let value = r.max(g).max(b);
                light += value;
                // Saturated colors count toward brightness but not as shadows.
                if value > 0.0 && (value - r.min(g).min(b)) / value > 0.6 {
                    continue;
                }
                if value < 0.15 {
                    darkness += 1.5;
                } else if value < 0.4 {
                    darkness += 0.5;
                }
            }
        }
        darkness / f64::from(TILE * TILE)
    };
    let starts = [0, TILE, 2 * TILE, 3 * TILE];
    let tiles = starts.map(|top| starts.map(|left| tile(left, top)));
    (light / f64::from(SIZE * SIZE), tiles)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn gaussian_curve(strength: f64, peak: f64, width: f64) -> [u8; 256] {
    std::array::from_fn(|level| {
        let x = (level as f64 / 255.0).powf(1.0 / 1.1);
        let distance = (x - peak) / width;
        let lift = 0.07 * strength * (-distance * distance).exp();
        let fade = (-10.0 * (x - 0.5).max(0.0)).exp();
        ((x + lift * fade).clamp(0.0, 1.0) * 255.0).round() as u8
    })
}

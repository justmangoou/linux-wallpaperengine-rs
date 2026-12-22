//! Image-similarity metrics used to compare our output against upstream screenshots.

use image::RgbImage;

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Metrics {
    pub psnr: f64,
    pub ssim: f64,
    pub max_delta: u8,
    /// Fraction (0..1) of pixels whose max channel delta exceeds `threshold`.
    pub frac_over_threshold: f64,
}

pub fn compare(a: &RgbImage, b: &RgbImage, threshold: u8) -> Option<Metrics> {
    if a.dimensions() != b.dimensions() {
        return None;
    }
    let (w, h) = (a.width() as usize, a.height() as usize);
    let (mut sse, mut max_d, mut over) = (0f64, 0u8, 0usize);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        let mut px_max = 0u8;
        for c in 0..3 {
            let d = pa[c].abs_diff(pb[c]);
            sse += (d as f64).powi(2);
            px_max = px_max.max(d);
        }
        max_d = max_d.max(px_max);
        if px_max > threshold {
            over += 1;
        }
    }
    let n = (w * h) as f64;
    let mse = sse / (n * 3.0);
    let psnr = if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64.powi(2) / mse).log10() };
    Some(Metrics { psnr, ssim: ssim(a, b), max_delta: max_d, frac_over_threshold: over as f64 / n })
}

/// Structural similarity on luma (library implementation, `image-compare`).
fn ssim(a: &RgbImage, b: &RgbImage) -> f64 {
    let (ga, gb) = (image::DynamicImage::ImageRgb8(a.clone()).to_luma8(), image::DynamicImage::ImageRgb8(b.clone()).to_luma8());
    image_compare::gray_similarity_structure(&image_compare::Algorithm::MSSIMSimple, &ga, &gb).map(|r| r.score).unwrap_or(0.0)
}

/// Amplified absolute-difference image for visual inspection.
pub fn diff_image(a: &RgbImage, b: &RgbImage) -> Option<RgbImage> {
    if a.dimensions() != b.dimensions() {
        return None;
    }
    let mut out = RgbImage::new(a.width(), a.height());
    for (o, (pa, pb)) in out.pixels_mut().zip(a.pixels().zip(b.pixels())) {
        for c in 0..3 {
            o[c] = pa[c].abs_diff(pb[c]).saturating_mul(8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn identical_images_are_perfect() {
        let a = RgbImage::from_fn(64, 64, |x, y| Rgb([(x * 4) as u8, (y * 4) as u8, 7]));
        let m = compare(&a, &a, 2).unwrap();
        assert!(m.psnr.is_infinite());
        assert!((m.ssim - 1.0).abs() < 1e-9);
        assert_eq!(m.max_delta, 0);
        assert_eq!(m.frac_over_threshold, 0.0);
    }

    #[test]
    fn different_images_score_lower() {
        let a = RgbImage::from_fn(64, 64, |x, y| Rgb([(x * 4) as u8, (y * 4) as u8, 7]));
        let b = RgbImage::from_fn(64, 64, |x, y| Rgb([(y * 4) as u8, (x * 4) as u8, 200]));
        let m = compare(&a, &b, 2).unwrap();
        assert!(m.ssim < 0.9 && m.psnr < 30.0 && m.max_delta > 100);
    }

    #[test]
    fn size_mismatch_is_none() {
        assert!(compare(&RgbImage::new(8, 8), &RgbImage::new(9, 8), 2).is_none());
    }
}

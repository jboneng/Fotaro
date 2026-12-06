//! Detail (LrC's Detail panel): sharpening and noise reduction, done last, on the rendered
//! image's lightness and colour (Oklab L and a, b).
//!
//! Radii are in pixels of the full-size photo and scale with the image being rendered, so a
//! 1:1 view and an export agree; a small screen-sized preview shows a scaled-down effect,
//! as in LrC.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::local::box_blur_par;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detail {
    /// Sharpening: Amount 0..150, Radius 0.5..3 px, Detail 0..100, Masking 0..100.
    pub sharpen_amount: f32,
    pub sharpen_radius: f32,
    pub sharpen_detail: f32,
    pub sharpen_masking: f32,
    /// Sharpening leaves the photo's grain and noise alone: only what stands out of them
    /// is sharpened (see [`NoiseFloor`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sharpen_protect: bool,
    /// Noise reduction, luminance: amount, Detail, Contrast (0..100).
    pub luminance: f32,
    pub luminance_detail: f32,
    pub luminance_contrast: f32,
    /// Noise reduction, colour: amount, Detail, Smoothness (0..100).
    pub color: f32,
    pub color_detail: f32,
    pub color_smoothness: f32,
    /// Grain reduction: how much of the photo's film grain is taken out (0..100), and up
    /// to how large its clumps are (0..100: the finest only .. all sizes).
    #[serde(skip_serializing_if = "is_zero")]
    pub grain: f32,
    #[serde(skip_serializing_if = "is_fifty")]
    pub grain_size: f32,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

fn is_fifty(v: &f32) -> bool {
    *v == 50.0
}

impl Default for Detail {
    /// Nothing applied (the defaults of rendered files, and of settings saved before
    /// Detail existed).
    fn default() -> Self {
        Detail {
            sharpen_amount: 0.0,
            sharpen_radius: 1.0,
            sharpen_detail: 25.0,
            sharpen_masking: 0.0,
            sharpen_protect: false,
            luminance: 0.0,
            luminance_detail: 50.0,
            luminance_contrast: 0.0,
            color: 0.0,
            color_detail: 50.0,
            color_smoothness: 50.0,
            grain: 0.0,
            grain_size: 50.0,
        }
    }
}

impl Detail {
    /// LrC's defaults for RAW files: some sharpening and colour noise reduction (raw data
    /// is soft and has colour noise; rendered files had theirs done already).
    pub fn raw() -> Detail {
        Detail { sharpen_amount: 40.0, color: 25.0, ..Detail::default() }
    }

    pub fn is_active(&self) -> bool {
        self.sharpen_amount > 0.0 || self.luminance > 0.0 || self.color > 0.0 || self.grain > 0.0
    }

    /// Pixels around a region the filters reach into, at `scale` (rendered pixels per
    /// full-size pixel).
    pub(super) fn margin(&self, scale: f32) -> usize {
        let sharpen = 3.0 * self.sharpen_radius;
        let color = colour_radius(self) as f32;
        // (Masking in a small render looks WIDE around, whatever the scale.)
        let masking =
            if self.sharpen_masking > 0.0 && scale < 1.0 { (3.0 * WIDE).ceil() as usize + 2 } else { 0 };
        // (And telling grain from edges, a pixel.)
        let masking = masking.max(if self.sharpen_protect { 7 } else { 0 });
        // Grain reduction reaches twice each of its spacings, one after the other.
        let grain =
            if self.grain > 0.0 { 2 * grain_spacings(scale).iter().map(|s| s.1).sum::<usize>() } else { 0 };
        (((sharpen.max(color).max(3.0) * scale).ceil() as usize) * 2 + 3 * self.grid(scale) + 2).max(masking)
            + grain
    }

    /// The grid a region's filtered area must start on (colour noise reduction works in
    /// blocks), so a region renders exactly like the same part of the whole image.
    pub(super) fn grid(&self, scale: f32) -> usize {
        if self.color > 0.0 { colour_block(self, scale) } else { 1 }
    }
}

/// A Detail panel slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetailParam {
    SharpenAmount,
    SharpenRadius,
    SharpenDetail,
    SharpenMasking,
    Luminance,
    LuminanceDetail,
    LuminanceContrast,
    Color,
    ColorDetail,
    ColorSmoothness,
    GrainReduction,
    GrainReductionSize,
}

impl DetailParam {
    /// Every one, in the panel's order.
    pub const ALL: [DetailParam; 12] = [
        Self::SharpenAmount,
        Self::SharpenRadius,
        Self::SharpenDetail,
        Self::SharpenMasking,
        Self::Luminance,
        Self::LuminanceDetail,
        Self::LuminanceContrast,
        Self::Color,
        Self::ColorDetail,
        Self::ColorSmoothness,
        Self::GrainReduction,
        Self::GrainReductionSize,
    ];

    pub const SHARPENING: [DetailParam; 4] =
        [Self::SharpenAmount, Self::SharpenRadius, Self::SharpenDetail, Self::SharpenMasking];
    pub const NOISE: [DetailParam; 6] = [
        Self::Luminance,
        Self::LuminanceDetail,
        Self::LuminanceContrast,
        Self::Color,
        Self::ColorDetail,
        Self::ColorSmoothness,
    ];
    pub const GRAIN: [DetailParam; 2] = [Self::GrainReduction, Self::GrainReductionSize];

    pub fn label(self) -> &'static str {
        match self {
            Self::SharpenAmount => "Amount",
            Self::SharpenRadius => "Radius",
            Self::SharpenDetail | Self::LuminanceDetail | Self::ColorDetail => "Detail",
            Self::SharpenMasking => "Masking",
            Self::Luminance => "Luminance",
            Self::LuminanceContrast => "Contrast",
            Self::Color => "Color",
            Self::ColorSmoothness => "Smoothness",
            Self::GrainReduction => "Amount",
            Self::GrainReductionSize => "Size",
        }
    }

    /// The History name's group ("Sharpening", "Noise Reduction", "Grain Reduction").
    pub fn group(self) -> &'static str {
        if Self::SHARPENING.contains(&self) {
            "Sharpening"
        } else if Self::GRAIN.contains(&self) {
            "Grain Reduction"
        } else {
            "Noise Reduction"
        }
    }

    pub fn range(self) -> (f32, f32) {
        match self {
            Self::SharpenAmount => (0.0, 150.0),
            Self::SharpenRadius => (0.5, 3.0),
            _ => (0.0, 100.0),
        }
    }

    pub fn get(self, d: &Detail) -> f32 {
        *match self {
            Self::SharpenAmount => &d.sharpen_amount,
            Self::SharpenRadius => &d.sharpen_radius,
            Self::SharpenDetail => &d.sharpen_detail,
            Self::SharpenMasking => &d.sharpen_masking,
            Self::Luminance => &d.luminance,
            Self::LuminanceDetail => &d.luminance_detail,
            Self::LuminanceContrast => &d.luminance_contrast,
            Self::Color => &d.color,
            Self::ColorDetail => &d.color_detail,
            Self::ColorSmoothness => &d.color_smoothness,
            Self::GrainReduction => &d.grain,
            Self::GrainReductionSize => &d.grain_size,
        }
    }

    pub fn get_mut(self, d: &mut Detail) -> &mut f32 {
        match self {
            Self::SharpenAmount => &mut d.sharpen_amount,
            Self::SharpenRadius => &mut d.sharpen_radius,
            Self::SharpenDetail => &mut d.sharpen_detail,
            Self::SharpenMasking => &mut d.sharpen_masking,
            Self::Luminance => &mut d.luminance,
            Self::LuminanceDetail => &mut d.luminance_detail,
            Self::LuminanceContrast => &mut d.luminance_contrast,
            Self::Color => &mut d.color,
            Self::ColorDetail => &mut d.color_detail,
            Self::ColorSmoothness => &mut d.color_smoothness,
            Self::GrainReduction => &mut d.grain,
            Self::GrainReductionSize => &mut d.grain_size,
        }
    }
}

/// The colour noise reduction's reach in full-size pixels.
fn colour_radius(d: &Detail) -> usize {
    (3.0 + 9.0 * d.color_smoothness / 100.0).round() as usize
}

/// Gaussian-like blur of a plane: three box blurs for wide ones, a small kernel otherwise.
fn blur(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma >= 2.0 {
        // Three box passes of radius r approximate a Gaussian with σ² = 3·r(r+1)/3.
        let r = ((sigma * sigma + 0.25).sqrt() - 0.5).round().max(1.0) as usize;
        return box_blur_par(&box_blur_par(&box_blur_par(src, w, h, r), w, h, r), w, h, r);
    }
    let sigma = sigma.max(0.1);
    let radius = (sigma * 3.0).ceil() as isize;
    let kernel: Vec<f32> =
        (-radius..=radius).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|k| k / sum).collect();
    let at = |v: isize, n: usize| v.clamp(0, n as isize - 1) as usize;
    let mut rows = vec![0.0; src.len()];
    rows.par_chunks_mut(w).zip(src.par_chunks(w)).for_each(|(out, line)| {
        for (x, o) in out.iter_mut().enumerate() {
            *o = kernel
                .iter()
                .enumerate()
                .map(|(k, c)| c * line[at(x as isize + k as isize - radius, w)])
                .sum();
        }
    });
    let mut out = vec![0.0; src.len()];
    out.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
        for (k, c) in kernel.iter().enumerate() {
            let row = &rows[at(y as isize + k as isize - radius, h) * w..][..w];
            line.iter_mut().zip(row).for_each(|(o, v)| *o += c * v);
        }
    });
    out
}

/// Guided filter (He et al.) with a plane as its own guide (edge-preserving smoothing):
/// `eps` sets how strong an edge must be to be kept. The guide's statistics are also the
/// input's, so it needs four box blurs instead of six.
fn self_guided(i: &[f32], w: usize, h: usize, r: usize, eps: f32) -> Vec<f32> {
    let (mi, mii) = guide_stats(i, w, h, r);
    let (a, b): (Vec<f32>, Vec<f32>) = (0..i.len())
        .into_par_iter()
        .map(|k| {
            let var = mii[k] - mi[k] * mi[k];
            let a = var / (var + eps);
            (a, mi[k] - a * mi[k])
        })
        .unzip();
    drop((mi, mii));
    let (ma, mb) = rayon::join(|| box_blur_par(&a, w, h, r), || box_blur_par(&b, w, h, r));
    (0..i.len()).into_par_iter().map(|k| ma[k] * i[k] + mb[k]).collect()
}

/// The colour noise reduction's block size (a "fast guided filter"): colour noise is
/// coarse, so the filter's coefficients are found on an image averaged in blocks, then
/// applied at full resolution against the full-resolution lightness.
fn colour_block(d: &Detail, scale: f32) -> usize {
    (colour_radius(d) as f32 * scale / 2.5).round().clamp(2.0, 4.0) as usize
}

/// Average `s × s` blocks of a plane (partial blocks at the right and bottom).
fn downsample(p: &[f32], w: usize, h: usize, s: usize) -> (Vec<f32>, usize, usize) {
    let (lw, lh) = (w.div_ceil(s), h.div_ceil(s));
    let mut out = vec![0.0; lw * lh];
    out.par_chunks_mut(lw).enumerate().for_each(|(v, line)| {
        let ys = v * s..((v + 1) * s).min(h);
        let rows = ys.len() as f32;
        for y in ys {
            let row = &p[y * w..(y + 1) * w];
            for (o, block) in line.iter_mut().zip(row.chunks(s)) {
                *o += block.iter().sum::<f32>();
            }
        }
        for (u, o) in line.iter_mut().enumerate() {
            *o /= rows * (((u + 1) * s).min(w) - u * s) as f32;
        }
    });
    (out, lw, lh)
}

/// Bilinear taps into a block-averaged axis of `low` samples for each of `n` pixels.
fn taps(n: usize, s: usize, low: usize) -> Vec<(usize, usize, f32)> {
    (0..n)
        .map(|x| {
            let f = ((x as f32 + 0.5) / s as f32 - 0.5).clamp(0.0, (low - 1) as f32);
            let u0 = f as usize;
            (u0, (u0 + 1).min(low - 1), f - u0 as f32)
        })
        .collect()
}

/// The guide's local mean and mean square, shared by filters with the same guide.
pub(super) fn guide_stats(i: &[f32], w: usize, h: usize, r: usize) -> (Vec<f32>, Vec<f32>) {
    let ii: Vec<f32> = i.par_iter().map(|x| x * x).collect();
    rayon::join(|| box_blur_par(i, w, h, r), || box_blur_par(&ii, w, h, r))
}

/// The guided filter's smoothed linear coefficients: the output is `ma · i + mb`.
#[allow(clippy::too_many_arguments)]
pub(super) fn guided_coeffs(
    i: &[f32],
    mi: &[f32],
    mii: &[f32],
    p: &[f32],
    w: usize,
    h: usize,
    r: usize,
    eps: f32,
) -> (Vec<f32>, Vec<f32>) {
    let ip: Vec<f32> = i.par_iter().zip(p).map(|(x, y)| x * y).collect();
    let (mp, mip) = rayon::join(|| box_blur_par(p, w, h, r), || box_blur_par(&ip, w, h, r));
    drop(ip);
    let (a, b): (Vec<f32>, Vec<f32>) = (0..i.len())
        .into_par_iter()
        .map(|k| {
            let var = mii[k] - mi[k] * mi[k];
            let cov = mip[k] - mi[k] * mp[k];
            let a = cov / (var + eps);
            (a, mp[k] - a * mi[k])
        })
        .unzip();
    rayon::join(|| box_blur_par(&a, w, h, r), || box_blur_par(&b, w, h, r))
}

/// The difference across two pixels (to either side, and above and below, together) of
/// the plane `p` (`w × h`), at each pixel.
fn across(p: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut e = vec![0.0f32; w * h];
    e.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let row = |y: usize| &p[y * w..(y + 1) * w];
        let (up, here, down) = (row(y.saturating_sub(1)), row(y), row((y + 1).min(h - 1)));
        for (x, o) in out.iter_mut().enumerate() {
            let gx = here[(x + 1).min(w - 1)] - here[x.saturating_sub(1)];
            let gy = down[x] - up[x];
            *o = (gx * gx + gy * gy).sqrt();
        }
    });
    e
}

/// How strong an edge is at each pixel of the lightness `l` (`w × h`) for telling it from
/// grain: [`across`] the lightness blurred a little (a rendered pixel, whatever the
/// Radius: the floor is measured the same way).
fn fine_edges(l: &[f32], w: usize, h: usize) -> Vec<f32> {
    across(&blur(l, w, h, 1.0), w, h)
}

/// How many levels of lightness the grain is measured at.
const LEVELS: usize = 10;
/// Up to this many times the grain's own strength, an edge is grain and not sharpened;
/// from the second on it is the photo's, and sharpened in full. (Of grain's edges, one
/// in twenty is stronger than 2.45 times its strength.)
const GRAIN: [f32; 2] = [2.5, 4.0];
/// The same for the spread of the edges around a pixel, in times what the photo's
/// grain mostly stays under (see [`NoiseFloor`]).
const GRAIN_AROUND: [f32; 2] = [1.15, 1.5];
/// Patches up to this many times as strong as the calmest are grain too (film grain
/// differs with the colour it is in, by half again and more); stronger ones have
/// texture in them.
const GRAIN_APART: f32 = 2.0;

/// The spread of the edge strengths `e` (`w × h`) around each pixel (5 × 5): texture is
/// strong all over, grain only here and there.
fn spread_around(e: &[f32], w: usize, h: usize) -> Vec<f32> {
    let squares: Vec<f32> = e.iter().map(|e| e * e).collect();
    box_blur_par(&squares, w, h, 2).iter().map(|v| v.max(0.0).sqrt()).collect()
}

/// How strong the photo's own grain and noise are, as [`fine_edges`] sees them, at each
/// level of lightness (grain is stronger in some tones than in others): what sharpening
/// leaves alone when it is to (`Detail::sharpen_protect`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct NoiseFloor {
    /// The grain's strength.
    by_level: [f32; LEVELS],
    /// What the spread of the grain's edges around a pixel mostly (nine times in ten)
    /// stays under: how clumped the grain is says that, and it is measured.
    around: [f32; LEVELS],
}

impl NoiseFloor {
    /// Measured on `patches` of the photo as sharpening gets it (lightness after noise
    /// reduction; each with its width, height and the part to measure: left, top, width,
    /// height). In each patch and at each level, the usual strength (the median: the
    /// grain sets it, a few edges do not). Over the patches: the calmest quarter are
    /// grain for sure, and so are those up to [`GRAIN_APART`] times as strong; the
    /// strongest of these is what sharpening is to leave alone.
    pub(super) fn measure(patches: &[(Vec<f32>, usize, usize, [usize; 4])]) -> NoiseFloor {
        let mut found: [Vec<(f32, f32)>; LEVELS] = Default::default();
        for (l, w, h, [x0, y0, pw, ph]) in patches {
            let e = fine_edges(l, *w, *h);
            let around = spread_around(&e, *w, *h);
            let mut at: [(Vec<f32>, Vec<f32>); LEVELS] = Default::default();
            for y in *y0..y0 + ph {
                for x in *x0..x0 + pw {
                    let i = y * w + x;
                    let k = level(l[i]).0;
                    at[k].0.push(e[i]);
                    at[k].1.push(around[i]);
                }
            }
            for (k, (e, around)) in at.iter_mut().enumerate() {
                if e.len() >= 64 {
                    let (mid, most) = (e.len() / 2, e.len() * 9 / 10);
                    found[k].push((
                        *e.select_nth_unstable_by(mid, f32::total_cmp).1,
                        *around.select_nth_unstable_by(most, f32::total_cmp).1,
                    ));
                }
            }
        }
        let (mut by_level, mut around) = ([f32::NAN; LEVELS], [f32::NAN; LEVELS]);
        for (k, v) in found.iter_mut().enumerate() {
            if !v.is_empty() {
                v.sort_by(|a, b| a.0.total_cmp(&b.0));
                let calm = v[(v.len() - 1) / 4].0;
                let grain = v.iter().rev().find(|p| p.0 <= GRAIN_APART * calm).copied().unwrap_or(v[0]);
                // (The median of what grain alone gives is 1.18 times its strength.)
                (by_level[k], around[k]) = (grain.0 / 1.177, grain.1);
            }
        }
        // Levels the patches have nothing of: as the nearest that they have.
        let known: Vec<usize> = (0..LEVELS).filter(|k| by_level[*k].is_finite()).collect();
        for k in 0..LEVELS {
            if !by_level[k].is_finite() {
                let from = known.iter().min_by_key(|j| j.abs_diff(k));
                (by_level[k], around[k]) = from.map_or((0.0, 0.0), |j| (by_level[*j], around[*j]));
            }
        }
        NoiseFloor { by_level, around }
    }

    /// How much of the sharpening a pixel at lightness `l` gets (0: what is there is
    /// grain, 1: all of it), from how strong an edge it has (`e`) and how strong the
    /// edges around it are together (`around`, see [`spread_around`]).
    #[inline]
    fn clear(&self, l: f32, e: f32, around: f32) -> f32 {
        let (k, t) = level(l);
        let at = |v: &[f32; LEVELS]| v[k] + t * (v[(k + 1).min(LEVELS - 1)] - v[k]);
        let step = |range: [f32; 2], floor: f32, v: f32| {
            let x = ((v - range[0] * floor) / ((range[1] - range[0]) * floor).max(1e-9)).clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        };
        step(GRAIN, at(&self.by_level), e).max(step(GRAIN_AROUND, at(&self.around), around))
    }
}

/// The level of lightness `l` is at, and how far towards the next.
#[inline]
fn level(l: f32) -> (usize, f32) {
    let at = (l.clamp(0.0, 1.0) * LEVELS as f32 - 0.5).max(0.0);
    let k = (at as usize).min(LEVELS - 1);
    (k, at - k as f32)
}

/// The error function, to about 1e-6 (Abramowitz and Stegun 7.1.26 squared would be less;
/// this is 7.1.28).
fn erf(x: f32) -> f32 {
    let a = x.abs();
    let p = 1.0
        + a * (0.070_523_08
            + a * (0.042_282_01
                + a * (0.009_270_527 + a * (0.000_152_014_3 + a * (0.000_276_567_2 + a * 0.000_043_063_8)))));
    let p4 = (p * p) * (p * p);
    (1.0 - 1.0 / (p4 * p4 * p4 * p4)).copysign(x)
}

/// How far around a pixel the photo's lightness is blurred to tell an edge from a slope in
/// a small render (rendered pixels; see [`edge_strength`]).
const WIDE: f32 = 1.5;
/// How much making a photo smaller blurs it by itself (rendered pixels).
const RESIZED: f32 = 0.5;

/// How strong an edge the lightness `l` (`w × h`, rendered at `scale` rendered pixels per
/// full-size pixel) has at each pixel, as Masking measures it on the full-size photo: the
/// difference across two pixels of the lightness blurred by `radius` (`blurred`, the
/// same at this scale).
///
/// At full size that is what is computed. A smaller render cannot compute it that way:
/// an edge there is a pixel wide whatever it was, and dividing its slope by the scale
/// (which is right for a slope many pixels wide) makes every edge and all the grain
/// that many times too strong, so the fit view showed a far whiter mask than the 1:1
/// view. Instead, how wide what is at a pixel really is gets told from how much blurring
/// weakens it (a step loses most of its slope, a slope none), and from that and its
/// height, what the full-size photo measures there.
fn edge_strength(l: &[f32], blurred: &[f32], w: usize, h: usize, radius: f32, scale: f32) -> Vec<f32> {
    if scale >= 1.0 {
        let mut e = across(blurred, w, h);
        e.par_iter_mut().for_each(|v| *v /= scale);
        return e;
    }
    // A step of some height, blurred to a width `a` (its square, in rendered pixels: what
    // the photo and the resizing did), measures `height × erf(1 / √(2·a))` across two
    // pixels, and blurred by WIDE more, `height × erf(1 / √(2·(a + WIDE²)))`. The ratio
    // of the two says `a`; `a` and the height say what the full-size photo measures.
    let seen = |a: f32| erf(1.0 / (2.0 * a).sqrt());
    let own = RESIZED * RESIZED * (1.0 - scale * scale);
    const STEPS: usize = 96;
    // (ratio, what the full size measures per what is measured here), ever wider.
    let table: Vec<(f32, f32)> = (0..STEPS)
        .map(|k| {
            let a = own * (4000.0f32 / own).powf(k as f32 / (STEPS - 1) as f32);
            let full = ((a - own).max(0.0) / (scale * scale) + radius * radius).max(1e-4);
            (seen(a + WIDE * WIDE) / seen(a), seen(full) / seen(a))
        })
        .collect();
    let factor = |ratio: f32| -> f32 {
        let i = table.partition_point(|(r, _)| *r < ratio);
        match i {
            0 => table[0].1,
            i if i >= STEPS => table[STEPS - 1].1,
            i => {
                let ((r0, f0), (r1, f1)) = (table[i - 1], table[i]);
                f0 + (f1 - f0) * (ratio - r0) / (r1 - r0).max(1e-9)
            }
        }
    };
    let mut e = across(l, w, h);
    let wide = across(&blur(l, w, h, WIDE), w, h);
    e.par_iter_mut().zip(&wide).for_each(|(e, wide)| {
        if *e > 1e-6 {
            *e *= factor(wide / *e);
        }
    });
    e
}

/// How many sizes of grain are told apart: clumps about 1, 2, 4 and 8 full-size pixels
/// across.
pub(super) const BANDS: usize = 4;
/// How far apart in lightness two pixels may be and still be averaged together, in times
/// the grain's own strength there: more apart, and there is an edge between them.
const GRAIN_RANGE: f32 = 3.0;
/// The same for colour (Oklab a and b), a fixed distance: colour grain is weak next to a
/// change of colour.
const GRAIN_COLOUR: f32 = 0.03;

/// The sizes of grain a render at `scale` (rendered pixels per full-size pixel) has: which
/// of the [`BANDS`], and how many rendered pixels apart its neighbours are taken. The
/// finest are not in a small render at all (it averaged them away).
fn grain_spacings(scale: f32) -> Vec<(usize, usize)> {
    (0..BANDS)
        .filter_map(|k| {
            let apart = (1 << k) as f32 * scale;
            (apart >= 0.5).then(|| (k, (apart.round() as usize).max(1)))
        })
        .collect()
}

/// The planes `p` (`w × h`; lightness first) smoothed over 5 × 5 pixels `apart` from each
/// other. With a `range` (how far apart in lightness pixels still belong together, at
/// each level of lightness), only with those of its neighbours a pixel belongs with:
/// edges stay where they are and as sharp, and what is smoothed away next to one is
/// smoothed away as much as anywhere (no fringe of grain along edges). And where the
/// range says so, a speck that stands alone among its neighbours is smoothed with them all
/// (only at the finest sizes: further apart, the pixels of a soft edge stand alone too).
fn smoothed<const N: usize>(
    p: [&[f32]; N],
    w: usize,
    h: usize,
    apart: usize,
    range: Option<(&[f32; LEVELS], bool)>,
) -> [Vec<f32>; N] {
    const TAPS: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    // (The taps' weights together, and the pixel's own.)
    const WHOLE: f32 = 256.0;
    const CENTRE: f32 = 36.0;
    // The share of its neighbours a pixel belongs with: a speck below the first, a part of
    // the picture from the second.
    const ALONE: [f32; 2] = [0.04, 0.12];
    let at = |v: isize, n: usize| v.clamp(0, n as isize - 1) as usize;
    // Where each tap is, across.
    let across: Vec<[usize; 5]> = (0..w)
        .map(|x| std::array::from_fn(|k| at(x as isize + (k as isize - 2) * apart as isize, w)))
        .collect();
    let mut out: [Vec<f32>; N] = std::array::from_fn(|_| vec![0.0f32; w * h]);
    // (The planes' rows side by side, to fill them together.)
    let mut rows: Vec<Vec<&mut [f32]>> = (0..h).map(|_| Vec::with_capacity(N)).collect();
    for plane in out.iter_mut() {
        for (y, row) in plane.chunks_mut(w).enumerate() {
            rows[y].push(row);
        }
    }
    rows.par_iter_mut().enumerate().for_each(|(y, out)| {
        let down: [usize; 5] =
            std::array::from_fn(|j| at(y as isize + (j as isize - 2) * apart as isize, h) * w);
        for x in 0..w {
            let i = y * w + x;
            let here: [f32; N] = std::array::from_fn(|c| p[c][i]);
            let reach = range.map(|(r, _)| {
                let (k, t) = level(here[0]);
                let reach = r[k] + t * (r[(k + 1).min(LEVELS - 1)] - r[k]);
                1.0 / (reach * reach).max(1e-12)
            });
            let (mut sum, mut n) = ([0.0f32; N], 0.0f32);
            let mut plain = [0.0f32; N];
            for (j, tj) in TAPS.iter().enumerate() {
                for (k, tk) in TAPS.iter().enumerate() {
                    let q = down[j] + across[x][k];
                    let mut weight = tj * tk;
                    if let Some(reach) = reach {
                        let far = p[0][q] - here[0];
                        let mut apart2 = far * far * reach;
                        for c in 1..N {
                            let far = (p[c][q] - here[c]) * (1.0 / GRAIN_COLOUR);
                            apart2 += far * far;
                        }
                        let near = 1.0 / (1.0 + apart2);
                        weight *= near * near;
                    }
                    for c in 0..N {
                        sum[c] += weight * p[c][q];
                        plain[c] += tj * tk * p[c][q];
                    }
                    n += weight;
                }
            }
            // A pixel hardly any of its neighbours belong with is a speck, not a part of the
            // picture (a line or a corner has its own kind along it): smoothed with them all.
            let own = if range.is_some_and(|(_, specks)| specks) {
                ((n - CENTRE) / (WHOLE - CENTRE) - ALONE[0]) / (ALONE[1] - ALONE[0])
            } else {
                1.0
            };
            let own = own.clamp(0.0, 1.0);
            let own = own * own * (3.0 - 2.0 * own);
            for c in 0..N {
                out[c][x] = own * sum[c] / n + (1.0 - own) * plain[c] / WHOLE;
            }
        }
    });
    out
}

/// How strong the photo's grain is at each of its sizes (see [`BANDS`]) and each level
/// of lightness: what Grain Reduction takes out, and how it tells grain from the photo.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct GrainBands {
    by_band: [[f32; LEVELS]; BANDS],
}

impl GrainBands {
    /// Measured on `patches` of the photo developed up to Detail, rendered at `scale`
    /// (each: lightness, width, height and the part to measure: left, top, width,
    /// height). The lightness is smoothed size by size, and what each step takes away
    /// is that size's part; its usual strength in a patch, at each level, is the grain's
    /// where there is nothing else. Which patches those are: as for [`NoiseFloor`].
    pub(super) fn measure(patches: &[(Vec<f32>, usize, usize, [usize; 4])], scale: f32) -> GrainBands {
        let mut found: [[Vec<f32>; LEVELS]; BANDS] = Default::default();
        for (l, w, h, [x0, y0, pw, ph]) in patches {
            let mut now = l.clone();
            for (band, apart) in grain_spacings(scale) {
                let [next] = smoothed([&now], *w, *h, apart, None);
                let mut at: [Vec<f32>; LEVELS] = Default::default();
                for y in *y0..y0 + ph {
                    for x in *x0..x0 + pw {
                        let i = y * w + x;
                        at[level(l[i]).0].push((now[i] - next[i]).abs());
                    }
                }
                for (k, v) in at.iter_mut().enumerate() {
                    if v.len() >= 64 {
                        let mid = v.len() / 2;
                        // (A spread from a median: 1.4826 times it.)
                        found[band][k].push(1.4826 * *v.select_nth_unstable_by(mid, f32::total_cmp).1);
                    }
                }
                now = next;
            }
        }
        let mut by_band = [[f32::NAN; LEVELS]; BANDS];
        for band in 0..BANDS {
            for (k, v) in found[band].iter_mut().enumerate() {
                if !v.is_empty() {
                    v.sort_by(f32::total_cmp);
                    let calm = v[(v.len() - 1) / 4];
                    by_band[band][k] =
                        v.iter().rev().find(|s| **s <= GRAIN_APART * calm).copied().unwrap_or(v[0]);
                }
            }
            let known: Vec<usize> = (0..LEVELS).filter(|k| by_band[band][*k].is_finite()).collect();
            for k in 0..LEVELS {
                if !by_band[band][k].is_finite() {
                    by_band[band][k] =
                        known.iter().min_by_key(|j| j.abs_diff(k)).map_or(0.0, |j| by_band[band][*j]);
                }
            }
        }
        GrainBands { by_band }
    }

    /// The grain's strength, at each level of lightness, in everything from size `band`
    /// up: what is still in the picture when the finer sizes are smoothed away.
    fn from(&self, band: usize) -> [f32; LEVELS] {
        std::array::from_fn(|k| {
            (band..BANDS).map(|b| self.by_band[b][k] * self.by_band[b][k]).sum::<f32>().sqrt()
        })
    }
}

/// Grain Reduction on Oklab planes (see [`denoise`]): the picture is smoothed size by
/// size, never across an edge stronger than the grain (`bands` says how strong that is),
/// and of what each step takes away, the share the sliders ask for is taken out of the
/// photo: Amount of the finest, and of the coarser sizes as far as Size reaches. What
/// is left is the same photo with its grain turned down, not a smoothed one.
fn reduce_grain(planes: &mut [Vec<f32>; 3], w: usize, h: usize, d: &Detail, scale: f32, bands: &GrainBands) {
    let (amount, size) = ((d.grain / 100.0).clamp(0.0, 1.0), (d.grain_size / 100.0).clamp(0.0, 1.0));
    let grey = planes[1].par_iter().chain(planes[2].par_iter()).all(|v| v.abs() < 1e-3);
    let mut now: Vec<Vec<f32>> = if grey { vec![planes[0].clone()] } else { planes.to_vec() };
    for (band, apart) in grain_spacings(scale) {
        let share = amount * (1.0 + 3.0 * size - band as f32).clamp(0.0, 1.0);
        if share <= 0.0 {
            break;
        }
        let range = bands.from(band).map(|s| GRAIN_RANGE * s);
        // (A photo without colour has no colour grain: its lightness alone.)
        let next: Vec<Vec<f32>> = if grey {
            smoothed([&now[0]], w, h, apart, Some((&range, band < 3))).into()
        } else {
            smoothed([&now[0], &now[1], &now[2]], w, h, apart, Some((&range, band < 3))).into()
        };
        for c in 0..next.len() {
            planes[c]
                .par_iter_mut()
                .zip(now[c].par_iter().zip(&next[c]))
                .for_each(|(v, (a, b))| *v -= share * (a - b));
        }
        now = next;
    }
}

/// Apply Detail to Oklab planes (L, a, b) of a `w × h` image rendered at `scale` rendered
/// pixels per full-size pixel.
#[cfg(test)]
pub(super) fn apply(
    planes: &mut [Vec<f32>; 3],
    w: usize,
    h: usize,
    d: &Detail,
    scale: f32,
    view: Option<SharpenView>,
) {
    denoise(planes, w, h, d, scale, None);
    sharpen(planes, w, h, d, scale, view, None);
}

/// Detail's noise and grain reduction (see [`apply`]). Grain is reduced when `bands` say
/// how strong the photo's is.
pub(super) fn denoise(
    planes: &mut [Vec<f32>; 3],
    w: usize,
    h: usize,
    d: &Detail,
    scale: f32,
    bands: Option<&GrainBands>,
) {
    let px = |full: f32| (full * scale).max(0.0);

    // Grain first: the noise reductions then work on what is left of it.
    if d.grain > 0.0
        && let Some(bands) = bands
    {
        reduce_grain(planes, w, h, d, scale, bands);
    }

    // Colour noise: smooth a and b, guided by lightness so colour edges along real edges
    // stay. Done in blocks (see `colour_block`); the planes must start on the block grid.
    if d.color > 0.0 {
        let s = colour_block(d, scale);
        let r = ((px(colour_radius(d) as f32) / s as f32).round() as usize).max(1);
        let eps = 0.0004 + 0.02 * (1.0 - d.color_detail / 100.0).powi(2);
        let k = d.color / 100.0;
        let [l, a, b] = planes;
        let l = &*l;
        let (ll, lw, lh) = downsample(l, w, h, s);
        let (mi, mii) = guide_stats(&ll, lw, lh, r);
        let (xt, yt) = (taps(w, s, lw), taps(h, s, lh));
        let smooth = |p: &mut Vec<f32>| {
            let (pl, ..) = downsample(p, w, h, s);
            let (ma, mb) = guided_coeffs(&ll, &mi, &mii, &pl, lw, lh, r, eps);
            p.par_chunks_mut(w).zip(l.par_chunks(w)).enumerate().for_each(|(y, (row, lrow))| {
                let (v0, v1, fy) = yt[y];
                let (r0, r1) = (v0 * lw, v1 * lw);
                for ((v, lv), &(u0, u1, fx)) in row.iter_mut().zip(lrow).zip(&xt) {
                    let at = |m: &[f32]| {
                        let top = m[r0 + u0] + fx * (m[r0 + u1] - m[r0 + u0]);
                        let bottom = m[r1 + u0] + fx * (m[r1 + u1] - m[r1 + u0]);
                        top + fy * (bottom - top)
                    };
                    let smooth = at(&ma) * lv + at(&mb);
                    *v += k * (smooth - *v);
                }
            });
        };
        rayon::join(|| smooth(a), || smooth(b));
    }

    // Luminance noise: an edge-preserving smoothing of L; Detail keeps finer structure,
    // Contrast brings some of the removed local contrast back.
    if d.luminance > 0.0 {
        let r = (px(2.0).round() as usize).max(1);
        let amount = d.luminance / 100.0;
        let eps = amount * amount * 0.003 * (0.25 + 1.5 * (1.0 - d.luminance_detail / 100.0));
        let smooth = self_guided(&planes[0], w, h, r, eps.max(1e-6));
        let back = 0.5 * d.luminance_contrast / 100.0;
        planes[0].par_iter_mut().zip(&smooth).for_each(|(v, s)| {
            let s = *v + amount.min(1.0) * (s - *v);
            *v = s + back * (*v - s);
        });
    }
}

/// Detail's sharpening, or one of its previews, after [`denoise`]. With a `floor`, only
/// what stands out of the grain it says the photo has is sharpened.
pub(super) fn sharpen(
    planes: &mut [Vec<f32>; 3],
    w: usize,
    h: usize,
    d: &Detail,
    scale: f32,
    view: Option<SharpenView>,
    floor: Option<&NoiseFloor>,
) {
    let px = |full: f32| (full * scale).max(0.0);
    // Sharpening: unsharp mask on L. Detail limits halos (low Detail: small differences
    // only); Masking keeps it to edges.
    if let Some(SharpenView::Spots(t)) = view {
        // Edges at the scale of what is shown (a pixel or two), however large the photo.
        let blurred = blur(&planes[0], w, h, 1.5);
        let gain = 4.0 + 0.4 * f32::from(t.min(100));
        let edges =
            planes[0].iter().zip(&blurred).map(|(l, b)| ((l - b).abs() * gain).clamp(0.0, 1.0)).collect();
        planes[0] = edges;
        let [_, a, b] = planes;
        a.fill(0.0);
        b.fill(0.0);
        return;
    }
    if d.sharpen_amount > 0.0 || view.is_some() {
        let sigma = px(d.sharpen_radius);
        let blurred = blur(&planes[0], w, h, sigma);
        let k = 1.5 * d.sharpen_amount / 100.0;
        let limit = 0.02 + 0.3 * (d.sharpen_detail / 100.0).powi(2);
        let t0 = 0.12 * d.sharpen_masking / 100.0;
        let edges = (t0 > 0.0).then(|| edge_strength(&planes[0], &blurred, w, h, d.sharpen_radius, scale));
        let grain = floor.map(|f| {
            let fine = fine_edges(&planes[0], w, h);
            let around = spread_around(&fine, w, h);
            (f, fine, around)
        });
        let row = |y: usize| &blurred[y * w..(y + 1) * w];
        planes[0].par_chunks_mut(w).enumerate().for_each(|(y, line)| {
            let here = row(y);
            for (x, v) in line.iter_mut().enumerate() {
                let diff = *v - here[x];
                let soft = diff / (1.0 + diff.abs() / limit);
                // Masking: only where the (slightly blurred) lightness has an edge strong
                // enough; masking raises the bar.
                let m = if let Some(edges) = &edges {
                    let e = edges[y * w + x];
                    let t = ((e - t0) / 0.04).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                } else {
                    1.0
                };
                // Nor where what is there does not stand out of the photo's grain.
                let m = match &grain {
                    Some((floor, fine, around)) => m * floor.clear(*v, fine[y * w + x], around[y * w + x]),
                    None => m,
                };
                *v = match view {
                    // (Spots returned above.)
                    None | Some(SharpenView::Amount | SharpenView::Spots(_)) => (*v + k * m * soft).max(0.0),
                    // The detail sharpening adds, on grey, at a fixed strength.
                    Some(SharpenView::Edges) => (0.6 + 4.0 * soft).clamp(0.0, 1.0),
                    // White where sharpening applies.
                    Some(SharpenView::Mask) => m,
                };
            }
        });
    }
    // The views are greyscale.
    if view.is_some() {
        let [_, a, b] = planes;
        a.fill(0.0);
        b.fill(0.0);
    }
}

/// Masks' Sharpness and Noise on the lightness plane `l` (`w × h`), per pixel:
/// `sharpness` −1..+1 (sharpen like Amount 100 at +1; blur at −1) and `noise` 0..1 (like
/// Luminance noise reduction 100 at 1). `scale`: rendered pixels per full-size pixel.
pub(super) fn apply_local(l: &mut [f32], w: usize, h: usize, sharpness: &[f32], noise: &[f32], scale: f32) {
    let px = |full: f32| (full * scale).max(0.0);
    if noise.iter().any(|n| *n > 0.0) {
        let r = (px(2.0).round() as usize).max(1);
        let smooth = self_guided(l, w, h, r, 0.003);
        l.par_iter_mut().zip(&smooth).zip(noise).for_each(|((v, s), n)| {
            *v += n.clamp(0.0, 1.0) * (s - *v);
        });
    }
    if sharpness.iter().any(|s| *s != 0.0) {
        let blurred = blur(l, w, h, px(1.0).max(0.5));
        let limit = 0.02 + 0.3 * 0.25 * 0.25;
        l.par_iter_mut().zip(&blurred).zip(sharpness).for_each(|((v, b), s)| {
            if *s > 0.0 {
                let diff = *v - b;
                *v = (*v + 1.5 * s.min(1.0) * diff / (1.0 + diff.abs() / limit)).max(0.0);
            } else if *s < 0.0 {
                *v += (-s).min(1.0) * (b - *v);
            }
        });
    }
}

/// LrC's sharpening previews (Alt while dragging a Sharpening slider): the image in
/// greyscale so the effect is easier to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharpenView {
    /// The sharpened lightness (Amount).
    Amount,
    /// The edges sharpening enhances, on grey (Radius, Detail).
    Edges,
    /// Where sharpening applies: white, and black where Masking holds it back.
    Mask,
    /// The Remove tool's Visualize Spots: the edges of what is shown as white on black, so
    /// dust and blemishes stand out; the threshold (0..100) shows more as it rises.
    Spots(u8),
}

impl SharpenView {
    /// The preview for dragging `p`, if it has one.
    pub fn for_param(p: DetailParam) -> Option<SharpenView> {
        match p {
            DetailParam::SharpenAmount => Some(Self::Amount),
            DetailParam::SharpenRadius | DetailParam::SharpenDetail => Some(Self::Edges),
            DetailParam::SharpenMasking => Some(Self::Mask),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spread(v: &[f32]) -> f32 {
        let m = v.iter().sum::<f32>() / v.len() as f32;
        (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
    }

    #[test]
    fn small_blur_keeps_flat_areas_and_box_blur_matches_level() {
        let flat = vec![0.4; 64];
        assert!(blur(&flat, 8, 8, 0.8).iter().all(|v| (v - 0.4).abs() < 1e-5));
        assert!(blur(&flat, 8, 8, 4.0).iter().all(|v| (v - 0.4).abs() < 1e-5));
    }

    #[test]
    fn noise_reduction_smooths_and_sharpening_adds_contrast() {
        let (w, h) = (64, 64);
        // Mid-grey with pixel noise in L and in a.
        let noise = |i: usize| ((i * 2_654_435_761) % 97) as f32 / 97.0 - 0.5;
        let base = [
            (0..w * h).map(|i| 0.5 + 0.03 * noise(i)).collect::<Vec<f32>>(),
            (0..w * h).map(|i| 0.02 * noise(i + 7)).collect(),
            vec![0.0; w * h],
        ];
        let mut p = base.clone();
        apply(&mut p, w, h, &Detail { luminance: 80.0, color: 80.0, ..Detail::default() }, 1.0, None);
        assert!(spread(&p[0]) < spread(&base[0]) * 0.6, "luminance noise drops");
        assert!(spread(&p[1]) < spread(&base[1]) * 0.6, "colour noise drops");

        // A soft edge gets steeper with sharpening.
        let edge: Vec<f32> = (0..w * h).map(|i| if i % w < w / 2 { 0.3 } else { 0.7 }).collect();
        let soft = blur(&edge, w, h, 1.5);
        let mut s = [soft.clone(), vec![0.0; w * h], vec![0.0; w * h]];
        apply(&mut s, w, h, &Detail { sharpen_amount: 100.0, ..Detail::default() }, 1.0, None);
        let step = |v: &[f32]| v[w * 10 + w / 2] - v[w * 10 + w / 2 - 1];
        assert!(step(&s[0]) > step(&soft) * 1.2, "edge contrast rises");
        // Default settings do nothing.
        assert!(!Detail::default().is_active());
        assert!(Detail::raw().is_active());
    }
}

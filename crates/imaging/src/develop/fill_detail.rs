//! Remove: what a model's fill lacks, taken from the photo itself.
//!
//! The model fills at its own small size (512 px), whatever the size of the area in the
//! photo, so a large fill is soft and has no grain. Here the model's picture is kept for
//! what it is good at (structure and tone), and everything finer than it can draw is
//! copied from real pixels around the hole: for each part of the hole, from the place
//! outside it that looks most alike at the model's size (PatchMatch). Copied, not
//! averaged, so grain stays grain.
//!
//! Before that the model's picture is itself rebuilt from the photo at the model's size
//! (`rebuilt`): what the model drew softly or smeared comes out with the photo's
//! own edges, laid out as the model drew.

use image::{Rgb, RgbImage};

use super::heal::FillInput;
use rayon::prelude::*;

use super::local::box_blur_par;

/// A fill ready to keep: its picture, the part of the photo it covers (0..1), how much
/// detail it holds (model pixels per picture pixel, 1: all there is) and whether it is at
/// the photo's own size with the photo's fine detail.
pub struct FinishedFill {
    pub picture: RgbImage,
    pub rect: [f32; 4],
    pub detail: f32,
    pub full: bool,
}

/// Crops up to this side keep the model's picture as it is: there is little to add.
const PLAIN_SIDE: u32 = 640;
/// Half the side of the patches compared (7 × 7), in model pixels.
const PATCH: isize = 3;
/// Photo pixels kept around the hole in the picture.
const MARGIN: usize = 8;

/// Turn the model's result `out` (square, at the model's size, the whole of `input`'s
/// crop) into the fill to keep. A large crop gets the photo's fine detail (see the
/// module's notes) and a picture of the hole's box only, at the photo's size; a small one
/// the model's picture as it is. `seed` picks among equally good places to copy from.
pub fn finish_fill(input: &FillInput, out: &RgbImage, seed: u64) -> FinishedFill {
    finish_fill_with(input, out, &Finish { seed, ..Finish::default() })
}

/// How a fill is finished (see [`finish_fill_with`]).
#[derive(Clone, Copy)]
pub struct Finish<'a> {
    /// Picks among equally good places to copy detail from.
    pub seed: u64,
    /// The photo's depth map (white near, the whole untransformed photo): detail is then
    /// copied from places about as far away as what is behind the hole.
    pub depth: Option<&'a image::GrayImage>,
    /// Match the fill's tone to the photo along the hole's border.
    pub border: bool,
    /// Take soft colour casts out of the fill (see [`calm_colour`]).
    pub calm: bool,
    /// Take the detail from about this far from each part of the hole (of the crop's
    /// side, right and down), when a place there is alike enough.
    pub prefer: Option<[f32; 2]>,
    /// Rebuild the model's picture from the photo before its detail is added: what
    /// it drew softly comes out with the photo's own edges.
    pub rebuild: bool,
}

impl Default for Finish<'_> {
    fn default() -> Self {
        Finish { seed: 0, depth: None, border: true, calm: true, prefer: None, rebuild: true }
    }
}

/// [`finish_fill`] with the photo's depth map (white near, covering the whole untransformed
/// photo), when it has one: the fine detail is then copied from places about as far away
/// as what is behind the hole, so a wall's fill does not get its grain and texture from
/// the grass in front of it.
pub fn finish_fill_by_depth(
    input: &FillInput,
    out: &RgbImage,
    seed: u64,
    depth: Option<&image::GrayImage>,
) -> FinishedFill {
    finish_fill_with(input, out, &Finish { seed, depth, ..Finish::default() })
}

/// [`finish_fill`] as `how` says: first the fill's tone is matched to the photo along
/// the hole's border (see [`match_border`]), then a large crop gets the photo's detail.
pub fn finish_fill_with(input: &FillInput, out: &RgbImage, how: &Finish) -> FinishedFill {
    let side = input.image.width();
    let m = out.width();
    let calmed = (how.calm && m > 0).then(|| calm_colour(input, out));
    let out = calmed.as_ref().unwrap_or(out);
    let matched = (how.border && m > 0).then(|| match_border(input, out));
    let out = matched.as_ref().unwrap_or(out);
    if side > PLAIN_SIDE
        && m > 0
        && let Some(done) = with_detail(input, out, how)
    {
        return done;
    }
    let picture = image::imageops::resize(out, side, side, image::imageops::FilterType::Lanczos3);
    FinishedFill { picture, rect: input.rect, detail: (m as f32 / side as f32).min(1.0), full: false }
}

/// The hole of `input` at the model's size (`m` square): the cells with any of it.
fn hole_cells(input: &FillInput, m: usize) -> Vec<bool> {
    let side = input.image.width() as usize;
    let k = side as f32 / m as f32;
    let mut hole = vec![false; m * m];
    for (i, v) in input.mask.as_raw().iter().enumerate() {
        if *v > 0 {
            let (x, y) = (i % side, i / side);
            hole[((y as f32 / k) as usize).min(m - 1) * m + ((x as f32 / k) as usize).min(m - 1)] = true;
        }
    }
    hole
}

/// What else is to be removed (see [`FillInput::others`]) at the model's size.
fn other_cells(input: &FillInput, m: usize) -> Vec<bool> {
    let side = input.image.width() as usize;
    let k = side as f32 / m as f32;
    let mut cells = vec![false; m * m];
    if input.others.dimensions() == input.mask.dimensions() {
        for (i, v) in input.others.as_raw().iter().enumerate() {
            if *v > 0 {
                let (x, y) = (i % side, i / side);
                cells[((y as f32 / k) as usize).min(m - 1) * m + ((x as f32 / k) as usize).min(m - 1)] = true;
            }
        }
    }
    cells
}

/// The most a fill's tone is moved to meet the photo (of 255): what the model drew at
/// the border on purpose (something dark going on into the hole) is not undone.
const BORDER_MOST: f32 = 48.0;
/// Over how many cells along the border the difference is averaged (to either side):
/// grain and texture are not a difference in tone.
const BORDER_ALONG: usize = 6;

/// Up to this far apart (of 255) the photo outside the border and the fill inside it are
/// the same thing a shade off; from [`BORDER_OTHER`] on they are two things.
const BORDER_SAME: f32 = 20.0;
const BORDER_OTHER: f32 = 44.0;

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A soft colour cast up to this strong (of 255, off grey) is taken out whole; from
/// [`CAST_KEPT`] on it is colour the model meant.
const CAST_GONE: f32 = 12.0;
const CAST_KEPT: f32 = 36.0;
/// Where the fill is this much lighter or darker than its surroundings carried inward,
/// it is a thing the model drew, and its colour is its own.
const CAST_THING: [f32; 2] = [40.0, 90.0];
/// How broad a cast is, in cells (to either side).
const CAST_ACROSS: usize = 8;

/// The model's picture `out` without the soft colour casts models leave in a fill: a
/// greenish or yellowish cloud in a sky, the glow of what was removed. The hole's
/// surroundings carried smoothly inward say what colour a plain fill would have; where
/// the fill is off that colour broadly and only a little, and is not something the model
/// drew (clearly lighter or darker), the difference in colour is taken out. Light and
/// dark stay as drawn, and so does fine colour.
pub fn calm_colour(input: &FillInput, out: &RgbImage) -> RgbImage {
    let m = out.width() as usize;
    if m == 0 || out.height() as usize != m {
        return out.clone();
    }
    let hole = hole_cells(input, m);
    let other = other_cells(input, m);
    let n = m * m;
    // The surroundings, carried inward.
    let mut plain = vec![0.0f32; 3 * n];
    let unknown: Vec<u8> = (0..n).map(|i| if hole[i] || other[i] { 255 } else { 0 }).collect();
    if unknown.iter().all(|u| *u > 0) || unknown.iter().all(|u| *u == 0) {
        return out.clone();
    }
    for (i, p) in out.pixels().enumerate() {
        if unknown[i] == 0 {
            for c in 0..3 {
                plain[3 * i + c] = f32::from(p[c]);
            }
        }
    }
    super::dust::fill_masked(&mut plain, m, m, &unknown);
    // How far the fill is off it: in light, and in colour apart from light.
    let inside: Vec<f32> = hole.iter().map(|h| if *h { 1.0 } else { 0.0 }).collect();
    let blur = |v: &[f32]| box_blur_par(&box_blur_par(v, m, m, CAST_ACROSS), m, m, CAST_ACROSS);
    let weight = blur(&inside);
    let mut off = vec![[0.0f32; 4]; n];
    for (i, p) in out.pixels().enumerate() {
        if hole[i] {
            let d: [f32; 3] = std::array::from_fn(|c| f32::from(p[c]) - plain[3 * i + c]);
            let light = 0.299 * d[0] + 0.587 * d[1] + 0.114 * d[2];
            off[i] = [d[0] - light, d[1] - light, d[2] - light, light];
        }
    }
    let broad: [Vec<f32>; 4] = std::array::from_fn(|c| {
        let plane: Vec<f32> = off.iter().map(|o| o[c]).collect();
        let sum = blur(&plane);
        (0..n).map(|i| sum[i] / weight[i].max(1e-6)).collect()
    });
    RgbImage::from_fn(m as u32, m as u32, |x, y| {
        let i = y as usize * m + x as usize;
        let p = out.get_pixel(x, y);
        if !hole[i] {
            return *p;
        }
        let cast = [broad[0][i], broad[1][i], broad[2][i]];
        let strong = cast.iter().fold(0.0f32, |a, v| a.max(v.abs()));
        let meant = smoothstep(CAST_GONE, CAST_KEPT, strong)
            .max(smoothstep(CAST_THING[0], CAST_THING[1], broad[3][i].abs()))
            .max(smoothstep(CAST_THING[0], CAST_THING[1], off[i][3].abs()));
        // (Colour only: a soft shade taken out the same way leaves a dark ring wherever
        // the hole touches something dark, whose darkness the surroundings carry inward.)
        Rgb(std::array::from_fn(|c| {
            (f32::from(p[c]) - (1.0 - meant) * cast[c]).round().clamp(0.0, 255.0) as u8
        }))
    })
}

/// The model's picture `out` with its tone matched to the photo along the hole's border:
/// where the fill meets the photo lighter, darker or of another colour than the photo is
/// right there (a sky or a wall drawn a shade off), the difference is taken off at the
/// border and, fading smoothly, across the hole. What the model drew stays as drawn, on
/// another level: the border no longer shows as a step.
pub fn match_border(input: &FillInput, out: &RgbImage) -> RgbImage {
    let m = out.width() as usize;
    if m == 0 || out.height() as usize != m {
        return out.clone();
    }
    let hole = hole_cells(input, m);
    let other = other_cells(input, m);
    // The photo as the model saw it.
    let photo =
        image::imageops::resize(&input.image, m as u32, m as u32, image::imageops::FilterType::Triangle);
    // At the hole's outermost cells: the photo right outside less the fill right inside.
    let mut diff = vec![0.0f32; 3 * m * m];
    let mut edge = vec![0.0f32; m * m];
    let mut known = vec![0.0f32; m * m];
    for y in 0..m {
        for x in 0..m {
            if !hole[y * m + x] {
                continue;
            }
            let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
            for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx < 0 || ny < 0 || nx >= m as isize || ny >= m as isize {
                    continue;
                }
                let j = ny as usize * m + nx as usize;
                if !hole[j] && !other[j] {
                    let p = photo.get_pixel(nx as u32, ny as u32);
                    for c in 0..3 {
                        sum[c] += f32::from(p[c]);
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                let o = out.get_pixel(x as u32, y as u32);
                let d: [f32; 3] = std::array::from_fn(|c| sum[c] / n - f32::from(o[c]));
                // A tone a shade off counts; something else outside than the model drew
                // inside (a tree the hole's border touches, sky drawn beside it) is no
                // difference in tone, and the fill is not to take its colour.
                let most = d.iter().fold(0.0f32, |a, v| a.max(v.abs()));
                let counts = 1.0 - smoothstep(BORDER_SAME, BORDER_OTHER, most);
                for c in 0..3 {
                    diff[3 * (y * m + x) + c] = counts * d[c];
                }
                edge[y * m + x] = 1.0;
                known[y * m + x] = counts;
            }
        }
    }
    if edge.iter().all(|e| *e == 0.0) {
        return out.clone();
    }
    // Averaged along the border.
    let blur = |v: &[f32]| box_blur_par(&box_blur_par(v, m, m, BORDER_ALONG), m, m, BORDER_ALONG);
    let weight = blur(&known);
    let mut level = vec![0.0f32; 3 * m * m];
    for c in 0..3 {
        let plane: Vec<f32> = (0..m * m).map(|i| diff[3 * i + c]).collect();
        let sum = blur(&plane);
        for i in 0..m * m {
            if edge[i] > 0.0 {
                // (Nothing near that counts: no difference to take off.)
                let near = (weight[i] * 40.0).min(1.0);
                level[3 * i + c] = near * (sum[i] / weight[i].max(1e-6)).clamp(-BORDER_MOST, BORDER_MOST);
            }
        }
    }
    // Across the hole: smoothly from what it is at the border.
    let unknown: Vec<u8> = edge.iter().map(|e| if *e > 0.0 { 0 } else { 255 }).collect();
    super::dust::fill_masked(&mut level, m, m, &unknown);
    RgbImage::from_fn(m as u32, m as u32, |x, y| {
        let i = y as usize * m + x as usize;
        let p = out.get_pixel(x, y);
        if !hole[i] {
            return *p;
        }
        Rgb(std::array::from_fn(|c| (f32::from(p[c]) + level[3 * i + c]).round().clamp(0.0, 255.0) as u8))
    })
}

fn with_detail(input: &FillInput, out: &RgbImage, how: &Finish) -> Option<FinishedFill> {
    let (seed, depth) = (how.seed, how.depth);
    let side = input.image.width() as usize;
    let m = out.width() as usize;
    let k = side as f32 / m as f32;
    let mask = input.mask.as_raw();
    // The hole's box in the crop, and the hole at the model's size (a cell with any of it).
    let (mut x0, mut y0, mut x1, mut y1) = (side, side, 0usize, 0usize);
    let mut hole = vec![false; m * m];
    for y in 0..side {
        for x in 0..side {
            if mask[y * side + x] > 0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                hole[((y as f32 / k) as usize).min(m - 1) * m + ((x as f32 / k) as usize).min(m - 1)] = true;
            }
        }
    }
    if x1 <= x0 {
        return None;
    }
    let guide: Vec<[f32; 3]> =
        out.pixels().map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])]).collect();
    // Nothing is copied from what else is to go, nor measured there.
    let other = other_cells(input, m);
    let taken: Vec<bool> = hole.iter().zip(&other).map(|(h, o)| *h || *o).collect();
    let far = depth.and_then(|d| distances(input.rect, d, &taken, m));
    let prefer = how.prefer.map(|p| (p[0] * m as f32, p[1] * m as f32));
    let (guide, from) = if how.rebuild {
        rebuilt(&guide, &hole, &taken, m, seed, far.as_ref(), prefer)?
    } else {
        let from = patch_match(&guide, &hole, &taken, m, seed, far.as_ref(), prefer)?;
        (guide, from)
    };

    // The photo's fine layer: each channel less its own blur at the size the model can
    // hold, the blur taken from outside the hole only (nothing of what is removed in it).
    let r = ((0.8 * k).round() as usize).max(1);
    let keep: Vec<f32> =
        (0..side * side).map(|i| if mask[i] > 0 || input.other_at(i) { 0.0 } else { 1.0 }).collect();
    let blur3 = |v: &[f32]| {
        box_blur_par(&box_blur_par(&box_blur_par(v, side, side, r), side, side, r), side, side, r)
    };
    let kept = blur3(&keep);
    let photo = input.image.as_raw();
    let fine: [Vec<f32>; 3] = std::array::from_fn(|c| {
        let p: Vec<f32> = (0..side * side).map(|i| f32::from(photo[3 * i + c]) * keep[i]).collect();
        let lo = blur3(&p);
        (0..side * side)
            .map(|i| if kept[i] > 0.05 { p[i] - keep[i] * lo[i] / kept[i] } else { 0.0 })
            .collect()
    });

    let fine_from = match_finely(&guide, &hole, &other, &from, m, side, seed);
    let g = fine_from.side;
    let kg = side as f32 / g as f32;
    let (bx, by) = (x0.saturating_sub(MARGIN), y0.saturating_sub(MARGIN));
    let (bw, bh) = ((x1 + MARGIN).min(side) - bx, (y1 + MARGIN).min(side) - by);
    let picture = RgbImage::from_fn(bw as u32, bh as u32, |px, py| {
        let (x, y) = (bx + px as usize, by + py as usize);
        let i = y * side + x;
        if mask[i] == 0 {
            return *input.image.get_pixel(x as u32, y as u32);
        }
        let cell = ((y as f32 / k) as usize).min(m - 1) * m + ((x as f32 / k) as usize).min(m - 1);
        // Where from: the place found finely, or (none there) the cell's.
        let at = ((y as f32 / kg) as usize).min(g - 1) * g + ((x as f32 / kg) as usize).min(g - 1);
        let (dx, dy, sure) = match fine_from.from[at] {
            Some((dx, dy)) => (f32::from(dx) * kg, f32::from(dy) * kg, fine_from.sure[at]),
            None => (f32::from(from[cell].0) * k, f32::from(from[cell].1) * k, 0.0),
        };
        let sx = (x as isize + dx.round() as isize).clamp(0, side as isize - 1) as usize;
        let sy = (y as isize + dy.round() as isize).clamp(0, side as isize - 1) as usize;
        let s = sy * side + sx;
        let (u, v) = ((x as f32 + 0.5) / k - 0.5, (y as f32 + 0.5) / k - 0.5);
        let coarse = sample(&guide, m, u, v);
        let mut value: [f32; 3] = std::array::from_fn(|c| coarse[c] + fine[c][s]);
        if sure > 0.0 && mask[s] == 0 && !input.other_at(s) {
            // The photo's own pixel from there, on the model's broad light and colour here.
            let here = sample(&fine_from.broad, m, u, v);
            let there =
                sample(&fine_from.broad_kept, m, (sx as f32 + 0.5) / k - 0.5, (sy as f32 + 0.5) / k - 0.5);
            for c in 0..3 {
                let whole = here[c] + f32::from(photo[3 * s + c]) - there[c];
                value[c] += sure * (whole - value[c]);
            }
        }
        Rgb(value.map(|v| v.round().clamp(0.0, 255.0) as u8))
    });
    let [l, t, rr, b] = input.rect;
    let (fw, fh) = ((rr - l) / side as f32, (b - t) / side as f32);
    let rect = [l + bx as f32 * fw, t + by as f32 * fh, l + (bx + bw) as f32 * fw, t + (by + bh) as f32 * fh];
    Some(FinishedFill { picture, rect, detail: 1.0, full: true })
}

/// Per cell of a picture: how far away (in cells) the place is that it takes from.
type Places = Vec<(i16, i16)>;

/// How many times the model's picture is rebuilt from the photo.
const REBUILDS: usize = 3;
/// Up to this far (of 255) off the model's picture, what was rebuilt is the same thing
/// in another tone; from the second on it is another thing.
const DRIFT: [f32; 2] = [8.0, 20.0];

/// The model's picture `guide` (`m` square) rebuilt in the hole from the photo around it,
/// and the place each cell of the hole then takes from. The model says what goes where;
/// what it drew is often soft. So each cell's surroundings are looked up in the photo
/// (see [`patch_match`]), every place found says what it would put on the cells it
/// covers, and those are averaged (the more alike the place, the more it counts); then
/// again from the picture so made, a few times over. What comes out is made of the
/// photo's own parts, laid out as the model drew.
///
/// In something smooth (a sky) places a shade lighter or darker look as alike as the
/// right one, and taken as they are they leave it in bands: where the rebuilt picture
/// is only a little off the model's, and broadly so, it is put back on the model's tone.
fn rebuilt(
    guide: &[[f32; 3]],
    hole: &[bool],
    taken: &[bool],
    m: usize,
    seed: u64,
    depths: Option<&(Vec<f32>, Vec<f32>)>,
    prefer: Option<(f32, f32)>,
) -> Option<(Vec<[f32; 3]>, Places)> {
    let mi = m as isize;
    let drawn = guide;
    let mut guide = guide.to_vec();
    let mut start: Option<Vec<(i16, i16)>> = None;
    let blur =
        |v: &[f32]| box_blur_par(&box_blur_par(&box_blur_par(v, m, m, BROAD), m, m, BROAD), m, m, BROAD);
    let inside: Vec<f32> = hole.iter().map(|h| f32::from(u8::from(*h))).collect();
    let all = blur(&inside);
    for round in 0..=REBUILDS {
        let passes = if round == 0 { 5 } else { 2 };
        let (from, unlike) =
            patch_match_from(&guide, hole, taken, m, seed, depths, prefer, start.as_deref(), passes)?;
        if round == REBUILDS {
            return Some((guide, from));
        }
        let voted: Vec<Option<[f32; 3]>> = (0..m * m)
            .into_par_iter()
            .map(|i| {
                if !hole[i] {
                    return None;
                }
                let (x, y) = ((i % m) as isize, (i / m) as isize);
                let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
                for dy in -PATCH..=PATCH {
                    for dx in -PATCH..=PATCH {
                        let (qx, qy) = (x - dx, y - dy);
                        if qx < 0 || qy < 0 || qx >= mi || qy >= mi {
                            continue;
                        }
                        let q = (qy * mi + qx) as usize;
                        if !hole[q] {
                            continue;
                        }
                        // What the place of `q` has where we are from it.
                        let s = ((y + isize::from(from[q].1)) * mi + x + isize::from(from[q].0)) as usize;
                        let w = (unlike[q] / 147.0 + 20.0).powi(-3);
                        for c in 0..3 {
                            sum[c] += w * guide[s][c];
                        }
                        n += w;
                    }
                }
                (n > 0.0).then(|| sum.map(|v| v / n))
            })
            .collect();
        // How far off the model's picture, where that is a difference in tone.
        let mut same = vec![0.0f32; m * m];
        let mut off = [vec![0.0f32; m * m], vec![0.0f32; m * m], vec![0.0f32; m * m]];
        for i in 0..m * m {
            if let Some(v) = voted[i] {
                let d: [f32; 3] = std::array::from_fn(|c| v[c] - drawn[i][c]);
                let most = d.iter().fold(0.0f32, |a, v| a.max(v.abs()));
                same[i] = 1.0 - smoothstep(DRIFT[0], DRIFT[1], most);
                for c in 0..3 {
                    off[c][i] = same[i] * d[c];
                }
            }
        }
        let weight = blur(&same);
        let off = off.map(|plane| blur(&plane));
        for i in 0..m * m {
            if let Some(v) = voted[i] {
                // (Little around that is the same thing: no tone to go back to.)
                let much = smoothstep(0.3, 0.7, weight[i] / all[i].max(1e-6));
                guide[i] = std::array::from_fn(|c| v[c] - much * off[c][i] / weight[i].max(1e-6));
            }
        }
        start = Some(from);
    }
    None
}

/// How broad the light and colour kept from the model are where the photo's own pixels
/// are taken whole: a blur this many cells to either side, three times over.
const BROAD: usize = 3;
/// Half the side of what is compared finely (7 × 7), in fine cells.
const FINE_PATCH: isize = 3;
/// How far apart (of 255, as a spread over what is compared) the model's picture and the
/// place found may be in their middle sizes for the photo's pixels to be taken whole, and
/// from where on only its finest detail is taken: there the model drew something the
/// photo has nowhere, and its picture stands.
const SURE: [f32; 2] = [7.0, 16.0];
/// Places this little apart in how alike they are (summed over what is compared: about
/// 3 of 255 each) are as good as each other.
const WITHIN_GRAIN: f32 = 1300.0;

/// The picture `guide` (`m` square) broadly: all of it, and what of it is to `keep`
/// (1, else 0) alone, with nothing of the rest in it.
fn broadly(guide: &[[f32; 3]], keep: &[f32], m: usize) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let blur =
        |v: &[f32]| box_blur_par(&box_blur_par(&box_blur_par(v, m, m, BROAD), m, m, BROAD), m, m, BROAD);
    let kept = blur(keep);
    let mut broad = vec![[0.0f32; 3]; m * m];
    let mut broad_kept = vec![[0.0f32; 3]; m * m];
    for c in 0..3 {
        let plane: Vec<f32> = guide.iter().map(|p| p[c]).collect();
        let all = blur(&plane);
        let masked: Vec<f32> = plane.iter().zip(keep).map(|(p, k)| p * k).collect();
        let part = blur(&masked);
        for i in 0..m * m {
            broad[i][c] = all[i];
            broad_kept[i][c] = if kept[i] > 0.05 { part[i] / kept[i] } else { all[i] };
        }
    }
    (broad, broad_kept)
}

/// Where each part of the hole takes from, found finely (see [`match_finely`]).
struct FineFrom {
    /// The side of the fine grid over the crop.
    side: usize,
    /// Per fine cell of the hole: how far away its place is (fine cells). `None` outside
    /// the hole and where no place was found.
    from: Vec<Option<(i16, i16)>>,
    /// How alike the place is (0: only its finest detail is to be taken, 1: all of it).
    sure: Vec<f32>,
    /// The model's picture, broadly (at the model's size): the light and colour that stay.
    broad: Vec<[f32; 3]>,
    /// The same from the photo to keep only (nothing of what is removed in it).
    broad_kept: Vec<[f32; 3]>,
}

/// The places `from` (per cell of the model's picture `guide`, `m` square) found again
/// twice as finely, and how alike each is. A cell is several photo pixels wide, and an
/// edge copied from a place a few pixels off lies beside the edge the model drew: soft,
/// with a halo. What is compared here is the picture's middle sizes (it less its own
/// broad blur: edges and texture, whatever the light), which say where an edge is far
/// more finely than a cell; around the hole, the photo's own, so that what is copied goes
/// on from what is there. Only near the place already found: which place is settled.
fn match_finely(
    guide: &[[f32; 3]],
    hole: &[bool],
    other: &[bool],
    from: &[(i16, i16)],
    m: usize,
    side: usize,
    seed: u64,
) -> FineFrom {
    let g = (2 * m).min(side).max(m);
    let s = g as f32 / m as f32;
    // Broadly: the picture as it is, and the photo to keep alone.
    let keep: Vec<f32> = (0..m * m).map(|i| if hole[i] || other[i] { 0.0 } else { 1.0 }).collect();
    let (broad, broad_kept) = broadly(guide, &keep, m);
    // The middle sizes, on the fine grid: of the model's picture, and of the photo to keep.
    let middle = |low: &[[f32; 3]]| -> Vec<[f32; 3]> {
        let d: Vec<[f32; 3]> =
            guide.iter().zip(low).map(|(p, l)| [p[0] - l[0], p[1] - l[1], p[2] - l[2]]).collect();
        (0..g * g)
            .into_par_iter()
            .map(|i| sample(&d, m, ((i % g) as f32 + 0.5) / s - 0.5, ((i / g) as f32 + 0.5) / s - 0.5))
            .collect()
    };
    let (drawn, real) = (middle(&broad), middle(&broad_kept));
    let cell_of = |i: usize| {
        let (x, y) = ((((i % g) as f32 + 0.5) / s) as usize, (((i / g) as f32 + 0.5) / s) as usize);
        y.min(m - 1) * m + x.min(m - 1)
    };
    let hole_g: Vec<bool> = (0..g * g).map(|i| hole[cell_of(i)]).collect();
    let other_g: Vec<bool> = (0..g * g).map(|i| other[cell_of(i)]).collect();
    // Places to take from: all of what is compared there is photo to keep.
    let gi = g as isize;
    let reach = FINE_PATCH + 1;
    let mut near = vec![0u32; (g + 1) * (g + 1)];
    for y in 0..g {
        for x in 0..g {
            near[(y + 1) * (g + 1) + x + 1] = u32::from(hole_g[y * g + x] || other_g[y * g + x])
                + near[y * (g + 1) + x + 1]
                + near[(y + 1) * (g + 1) + x]
                - near[y * (g + 1) + x];
        }
    }
    let free = |x: isize, y: isize| {
        if x < reach || y < reach || x >= gi - reach || y >= gi - reach {
            return false;
        }
        let (l, t, r, b) =
            ((x - reach) as usize, (y - reach) as usize, (x + reach + 1) as usize, (y + reach + 1) as usize);
        near[b * (g + 1) + r] + near[t * (g + 1) + l] == near[t * (g + 1) + r] + near[b * (g + 1) + l]
    };
    // How unlike a part of the hole and a place are: in the hole the model's picture
    // against the photo there, around it the photo against the photo (twice as dear:
    // that is what the fill has to go on from). Also how much of it was in the hole.
    let cost = |tx: isize, ty: isize, sx: isize, sy: isize, limit: f32| -> (f32, f32, f32) {
        let (mut sum, mut inside, mut n) = (0.0f32, 0.0f32, 0.0f32);
        for dy in -FINE_PATCH..=FINE_PATCH {
            let t_row = (ty + dy).clamp(0, gi - 1) * gi;
            let s_row = (sy + dy) * gi;
            for dx in -FINE_PATCH..=FINE_PATCH {
                let t = (t_row + (tx + dx).clamp(0, gi - 1)) as usize;
                let b = real[(s_row + sx + dx) as usize];
                let (a, dear) = if hole_g[t] {
                    (drawn[t], 1.0)
                } else if other_g[t] {
                    continue;
                } else {
                    (real[t], 2.0)
                };
                let d = (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
                sum += dear * d;
                if dear == 1.0 {
                    inside += d;
                    n += 3.0;
                }
            }
            if sum > limit {
                break;
            }
        }
        (sum, inside, n)
    };
    let mut state = seed ^ 0xD1B5_4A32_D192_ED03;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let cells: Vec<(isize, isize)> = (0..gi)
        .flat_map(|y| (0..gi).map(move |x| (x, y)))
        .filter(|(x, y)| hole_g[(y * gi + x) as usize])
        .collect();
    let mut fine: Vec<Option<(i16, i16)>> = vec![None; g * g];
    let mut best = vec![f32::MAX; g * g];
    for &(x, y) in &cells {
        let i = (y * gi + x) as usize;
        let (dx, dy) = from[cell_of(i)];
        let (dx, dy) = ((f32::from(dx) * s).round() as isize, (f32::from(dy) * s).round() as isize);
        // The cell's place, or the nearest to it that can be taken from.
        let found = (0..3isize)
            .flat_map(|r| (-r..=r).flat_map(move |oy| (-r..=r).map(move |ox| (ox, oy))))
            .find(|(ox, oy)| free(x + dx + ox, y + dy + oy));
        if let Some((ox, oy)) = found {
            fine[i] = Some(((dx + ox) as i16, (dy + oy) as i16));
            best[i] = cost(x, y, x + dx + ox, y + dy + oy, f32::MAX).0;
        }
    }
    for pass in 0..2 {
        let back = pass % 2 == 1;
        let step: isize = if back { 1 } else { -1 };
        for n in 0..cells.len() {
            let (x, y) = cells[if back { cells.len() - 1 - n } else { n }];
            let i = (y * gi + x) as usize;
            let consider =
                |sx: isize, sy: isize, slack: f32, fine: &mut [Option<(i16, i16)>], best: &mut [f32]| {
                    let d = ((sx - x) as i16, (sy - y) as i16);
                    if free(sx, sy) && fine[i] != Some(d) {
                        // (As good within the grain counts as the same: a neighbour's place is
                        // kept, another only taken when it is clearly better.)
                        let limit = if best[i] == f32::MAX {
                            f32::MAX
                        } else {
                            best[i] * (1.0 + slack) + slack.signum() * WITHIN_GRAIN
                        };
                        let c = cost(x, y, sx, sy, limit).0;
                        if c < limit {
                            (best[i], fine[i]) = (c, Some(d));
                        }
                    }
                };
            // A neighbour's answer, moved along with us: what is copied from side by
            // side has no seam in it.
            for (nx, ny) in [(x + step, y), (x, y + step)] {
                if nx >= 0
                    && ny >= 0
                    && nx < gi
                    && ny < gi
                    && let Some((dx, dy)) = fine[(ny * gi + nx) as usize]
                {
                    consider(x + isize::from(dx), y + isize::from(dy), 0.08, &mut fine, &mut best);
                }
            }
            // Around the best so far, ever nearer.
            for radius in [4isize, 2, 1, 1] {
                let Some((dx, dy)) = fine[i] else { break };
                let span = (2 * radius + 1) as u64;
                let sx = x + isize::from(dx) + (random() % span) as isize - radius;
                let sy = y + isize::from(dy) + (random() % span) as isize - radius;
                consider(sx, sy, -0.02, &mut fine, &mut best);
            }
        }
    }
    let mut sure = vec![0.0f32; g * g];
    for &(x, y) in &cells {
        let i = (y * gi + x) as usize;
        if let Some((dx, dy)) = fine[i] {
            let (_, inside, n) = cost(x, y, x + isize::from(dx), y + isize::from(dy), f32::MAX);
            sure[i] = 1.0 - smoothstep(SURE[0], SURE[1], (inside / n.max(1.0)).sqrt());
        }
    }
    FineFrom { side: g, from: fine, sure, broad, broad_kept }
}

/// The depth map's values (0..255, more is nearer) a cell of the crop `rect` at the model's
/// size (`m` square): as the map has them, and as they would be without what is removed
/// (in the hole, what is around it continued inward). `None` when there is nothing around.
fn distances(
    rect: [f32; 4],
    depth: &image::GrayImage,
    hole: &[bool],
    m: usize,
) -> Option<(Vec<f32>, Vec<f32>)> {
    let (dw, dh) = depth.dimensions();
    if dw == 0 || dh == 0 {
        return None;
    }
    let [l, t, r, b] = rect;
    let own: Vec<f32> = (0..m * m)
        .map(|i| {
            let u = l + ((i % m) as f32 + 0.5) / m as f32 * (r - l);
            let v = t + ((i / m) as f32 + 0.5) / m as f32 * (b - t);
            let x = ((u * dw as f32) as u32).min(dw - 1);
            let y = ((v * dh as f32) as u32).min(dh - 1);
            f32::from(depth.get_pixel(x, y)[0])
        })
        .collect();
    // The map's edges are soft: what is right around the hole still has some of what is
    // removed in it, and is left out.
    let holes: Vec<f32> = hole.iter().map(|h| f32::from(u8::from(*h))).collect();
    let grown = box_blur_par(&holes, m, m, 6);
    let keep: Vec<f32> = grown.iter().map(|v| if *v > 1e-4 { 0.0 } else { 1.0 }).collect();
    if keep.iter().all(|k| *k == 0.0) {
        return None;
    }
    let kept: Vec<f32> = own.iter().zip(&keep).map(|(d, k)| d * k).collect();
    let mut behind = own.clone();
    let mut open: Vec<bool> = keep.iter().map(|k| *k == 0.0).collect();
    let mut radius = 8;
    while radius < m && open.iter().any(|o| *o) {
        let (sum, n) = (box_blur_par(&kept, m, m, radius), box_blur_par(&keep, m, m, radius));
        for i in 0..m * m {
            if open[i] && n[i] > 0.02 {
                (behind[i], open[i]) = (sum[i] / n[i], false);
            }
        }
        radius *= 2;
    }
    Some((own, behind))
}

/// How much farther or nearer (in the depth map's 255 steps) a place may be than what is
/// behind the hole before it costs, and what each step over costs (per step squared; a
/// patch that looks quite alike costs a few thousand).
const DEPTH_SLACK: f32 = 10.0;
const DEPTH_COST: f32 = 30.0;

/// The picture `g` (`m` square) at a place between its pixels, smoothly (Catmull-Rom).
fn sample(g: &[[f32; 3]], m: usize, x: f32, y: f32) -> [f32; 3] {
    let weights = |t: f32| {
        [
            ((-0.5 * t + 1.0) * t - 0.5) * t,
            (1.5 * t - 2.5) * t * t + 1.0,
            ((-1.5 * t + 2.0) * t + 0.5) * t,
            (0.5 * t - 0.5) * t * t,
        ]
    };
    let (ix, iy) = (x.floor(), y.floor());
    let (wx, wy) = (weights(x - ix), weights(y - iy));
    let mut v = [0.0f32; 3];
    for (j, wyj) in wy.iter().enumerate() {
        let yy = (iy as isize + j as isize - 1).clamp(0, m as isize - 1) as usize;
        for (i, wxi) in wx.iter().enumerate() {
            let xx = (ix as isize + i as isize - 1).clamp(0, m as isize - 1) as usize;
            let p = g[yy * m + xx];
            for c in 0..3 {
                v[c] += wxi * wyj * p[c];
            }
        }
    }
    v
}

/// For each cell of the hole in `guide` (`m` square), how far away (in cells) the place
/// outside the hole is whose surroundings look most like its own: PatchMatch, a few
/// passes of taking a neighbour's answer when it is better and of looking at random ever
/// nearer the best so far. With `depths` (see [`distances`]), places as far away as what
/// is behind the hole are preferred. Nothing is taken from `taken` cells (the hole, and
/// whatever else is not the photo to keep). `None` when there is nowhere to take from.
fn patch_match(
    guide: &[[f32; 3]],
    hole: &[bool],
    taken: &[bool],
    m: usize,
    seed: u64,
    depths: Option<&(Vec<f32>, Vec<f32>)>,
    prefer: Option<(f32, f32)>,
) -> Option<Vec<(i16, i16)>> {
    patch_match_from(guide, hole, taken, m, seed, depths, prefer, None, 5).map(|(from, _)| from)
}

/// [`patch_match`] in `passes` passes, going on from the places `start` where given, and
/// with how unlike each cell's place was left.
#[allow(clippy::too_many_arguments)]
fn patch_match_from(
    guide: &[[f32; 3]],
    hole: &[bool],
    taken: &[bool],
    m: usize,
    seed: u64,
    depths: Option<&(Vec<f32>, Vec<f32>)>,
    prefer: Option<(f32, f32)>,
    start: Option<&[(i16, i16)]>,
    passes: usize,
) -> Option<(Places, Vec<f32>)> {
    let mi = m as isize;
    // Places to take from: a patch and a little more with nothing of the hole in it.
    let reach = PATCH + 2;
    let mut near = vec![0u32; (m + 1) * (m + 1)];
    for y in 0..m {
        for x in 0..m {
            near[(y + 1) * (m + 1) + x + 1] =
                u32::from(taken[y * m + x]) + near[y * (m + 1) + x + 1] + near[(y + 1) * (m + 1) + x]
                    - near[y * (m + 1) + x];
        }
    }
    let free = |x: isize, y: isize| {
        if x < reach || y < reach || x >= mi - reach || y >= mi - reach {
            return false;
        }
        let (l, t, r, b) =
            ((x - reach) as usize, (y - reach) as usize, (x + reach + 1) as usize, (y + reach + 1) as usize);
        near[b * (m + 1) + r] + near[t * (m + 1) + l] == near[t * (m + 1) + r] + near[b * (m + 1) + l]
    };
    let sources: Vec<(i16, i16)> = (0..mi)
        .flat_map(|y| (0..mi).map(move |x| (x, y)))
        .filter(|(x, y)| free(*x, *y))
        .map(|(x, y)| (x as i16, y as i16))
        .collect();
    if sources.is_empty() {
        return None;
    }
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    // How unlike the surroundings of a hole cell and of a source are (and, a little, how
    // far apart: nearer places have more alike light and grain). Stops once over `limit`.
    let cost = |tx: isize, ty: isize, sx: isize, sy: isize, limit: f32| -> f32 {
        // In steps, so that places side by side cost the same: the nearest place of all
        // would be another for every cell, with a seam between each.
        let mut sum = match prefer {
            // A place asked for: how far from it, counted finer and dearer.
            Some((px, py)) => {
                let far = ((sx - tx) as f32 - px).hypot((sy - ty) as f32 - py);
                800.0 * (far / 10.0).floor()
            }
            None => 100.0 * ((((sx - tx).pow(2) + (sy - ty).pow(2)) as f32).sqrt() / 48.0).floor(),
        };
        if let Some((own, behind)) = depths {
            let off = (own[(sy * mi + sx) as usize] - behind[(ty * mi + tx) as usize]).abs() - DEPTH_SLACK;
            if off > 0.0 {
                sum += DEPTH_COST * off * off;
            }
        }
        for dy in -PATCH..=PATCH {
            let t_row = (ty + dy).clamp(0, mi - 1) * mi;
            let s_row = (sy + dy) * mi;
            for dx in -PATCH..=PATCH {
                let a = guide[(t_row + (tx + dx).clamp(0, mi - 1)) as usize];
                let b = guide[(s_row + sx + dx) as usize];
                sum += (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
            }
            if sum > limit {
                return sum;
            }
        }
        sum
    };
    let mut from = vec![(0i16, 0i16); m * m];
    let mut best = vec![f32::MAX; m * m];
    let cells: Vec<(isize, isize)> = (0..mi)
        .flat_map(|y| (0..mi).map(move |x| (x, y)))
        .filter(|(x, y)| hole[(y * mi + x) as usize])
        .collect();
    for &(x, y) in &cells {
        let (mut sx, mut sy) = sources[(random() % sources.len() as u64) as usize];
        // Starting at the place asked for, where there is one to take from.
        if let Some((px, py)) = prefer {
            let (ax, ay) = (x + px.round() as isize, y + py.round() as isize);
            if free(ax, ay) {
                (sx, sy) = (ax as i16, ay as i16);
            }
        }
        let i = (y * mi + x) as usize;
        if let Some(start) = start {
            let (ax, ay) = (x + isize::from(start[i].0), y + isize::from(start[i].1));
            if free(ax, ay) {
                (sx, sy) = (ax as i16, ay as i16);
            }
        }
        from[i] = (sx - x as i16, sy - y as i16);
        best[i] = cost(x, y, isize::from(sx), isize::from(sy), f32::MAX);
    }
    for pass in 0..passes {
        let back = pass % 2 == 1;
        let step: isize = if back { 1 } else { -1 };
        for n in 0..cells.len() {
            let (x, y) = cells[if back { cells.len() - 1 - n } else { n }];
            let i = (y * mi + x) as usize;
            // `slack`: how much worse a place may be and still be taken (for a neighbour's
            // answer: cells that copy from side by side leave no seam in the grain).
            let consider = |sx: isize, sy: isize, slack: f32, from: &mut [(i16, i16)], best: &mut [f32]| {
                if free(sx, sy) && from[i] != ((sx - x) as i16, (sy - y) as i16) {
                    let limit = best[i] * (1.0 + slack) + 400.0 * slack.max(0.0);
                    let c = cost(x, y, sx, sy, limit);
                    if c < limit {
                        best[i] = c;
                        from[i] = ((sx - x) as i16, (sy - y) as i16);
                    }
                }
            };
            // A neighbour's answer, moved along with us.
            for (nx, ny) in [(x + step, y), (x, y + step)] {
                if nx >= 0 && ny >= 0 && nx < mi && ny < mi && hole[(ny * mi + nx) as usize] {
                    let (dx, dy) = from[(ny * mi + nx) as usize];
                    consider(x + isize::from(dx), y + isize::from(dy), 0.15, &mut from, &mut best);
                }
            }
            // At random around the best so far, ever nearer.
            let mut radius = mi;
            while radius >= 1 {
                let (cx, cy) = (x + isize::from(from[i].0), y + isize::from(from[i].1));
                let span = (2 * radius + 1) as u64;
                let sx = cx + (random() % span) as isize - radius;
                let sy = cy + (random() % span) as isize - radius;
                consider(sx, sy, -0.03, &mut from, &mut best);
                radius /= 2;
            }
        }
    }
    Some((from, best))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma};

    /// A grainy photo (coarse grain over a slope of grey), a round hole, and what a
    /// perfect model would give: the slope without the grain, at the model's size.
    fn case(side: u32, m: u32) -> (FillInput, RgbImage) {
        let grain = super::super::heal::noise_plane(0, 0, side as usize, side as usize, 1.0, 5);
        let level = |x: u32| 60.0 + 120.0 * x as f32 / side as f32;
        let image = RgbImage::from_fn(side, side, |x, y| {
            let v = (level(x) + 14.0 * grain[(y * side + x) as usize]).round().clamp(0.0, 255.0) as u8;
            Rgb([v, v, v])
        });
        let mask = GrayImage::from_fn(side, side, |x, y| {
            let d = (x as f32 - side as f32 / 2.0).hypot(y as f32 - side as f32 / 2.0);
            Luma([if d < side as f32 * 0.2 { 255 } else { 0 }])
        });
        let out = RgbImage::from_fn(m, m, |x, _| {
            let v = level(x * side / m + side / m / 2).round() as u8;
            Rgb([v, v, v])
        });
        let others = GrayImage::new(0, 0);
        (FillInput { image, mask, others, rect: [0.25, 0.25, 0.75, 0.75], gains: [1.0; 3] }, out)
    }

    /// The spread of pixels from their four neighbours' mean, where `inside` says.
    fn roughness(img: &RgbImage, inside: impl Fn(u32, u32) -> bool) -> f32 {
        let (mut sum, mut n) = (0.0f64, 0u32);
        for y in 1..img.height() - 1 {
            for x in 1..img.width() - 1 {
                if inside(x, y) {
                    let at = |x: u32, y: u32| f32::from(img.get_pixel(x, y)[0]);
                    let d = at(x, y) - 0.25 * (at(x - 1, y) + at(x + 1, y) + at(x, y - 1) + at(x, y + 1));
                    sum += f64::from(d * d);
                    n += 1;
                }
            }
        }
        (sum / f64::from(n.max(1))).sqrt() as f32
    }

    #[test]
    fn a_large_fill_gets_the_photos_grain_and_covers_the_hole_only() {
        let (side, m) = (1024u32, 256u32);
        let (input, out) = case(side, m);
        let done = finish_fill(&input, &out, 1);
        assert!(done.full && done.detail == 1.0);
        // The hole is 0.2 of the side in radius, about the middle: the picture is its box.
        let (w, h) = (done.picture.width(), done.picture.height());
        assert!((w as f32 - 0.4 * side as f32).abs() < 24.0 && w == h, "{w} x {h}");
        assert!((done.rect[0] - (0.25 + 0.5 * (0.3 - 8.0 / 1024.0))).abs() < 0.005, "{:?}", done.rect);
        assert!((done.rect[2] - done.rect[0] - 0.5 * w as f32 / side as f32).abs() < 1e-5);
        // As grainy inside as the photo is outside, and at the right level.
        let (c, r) = (w as f32 / 2.0, 0.17 * side as f32);
        let inside = |x: u32, y: u32| (x as f32 - c).hypot(y as f32 - c) < r;
        let (filled, photo) = (roughness(&done.picture, inside), roughness(&input.image, |_, _| true));
        assert!((filled / photo - 1.0).abs() < 0.2, "grain {filled} in the fill, {photo} in the photo");
        let middle = f32::from(done.picture.get_pixel(w / 2, h / 2)[0]);
        assert!((middle - 120.0).abs() < 45.0, "level {middle}");
        let mean: f32 =
            (0..w).map(|x| f32::from(done.picture.get_pixel(x, h / 2)[0])).sum::<f32>() / w as f32;
        assert!((mean - 120.0).abs() < 6.0, "mean level across the hole {mean}");
        // Outside the hole it is the photo, and the same every time.
        let at = |v: f32| ((v - 0.25) / 0.5 * side as f32).round() as u32;
        assert_eq!(done.picture.get_pixel(0, 0), input.image.get_pixel(at(done.rect[0]), at(done.rect[1])));
        assert_eq!(finish_fill(&input, &out, 1).picture, done.picture);
        assert_ne!(finish_fill(&input, &out, 2).picture, done.picture, "another seed, other places");
    }

    #[test]
    fn an_edge_through_a_large_fill_stays_sharp() {
        // A slanting edge (dark below, light above) through the hole; the model's picture
        // is the photo made small. The cells are 4 pixels wide: copied from a place found
        // only to the cell, the edge would lie up to 2 pixels beside itself.
        let (side, m) = (1024u32, 256u32);
        let level = |x: f32, y: f32| if y > 300.0 + 0.37 * x { 70.0 } else { 190.0 };
        let grain = super::super::heal::noise_plane(0, 0, side as usize, side as usize, 1.0, 5);
        let image = RgbImage::from_fn(side, side, |x, y| {
            let v = level(x as f32, y as f32) + 6.0 * grain[(y * side + x) as usize];
            Rgb([v.round().clamp(0.0, 255.0) as u8; 3])
        });
        let inside = |x: u32, y: u32| (x as f32 - 512.0).hypot(y as f32 - 490.0) < 150.0;
        let mask = GrayImage::from_fn(side, side, |x, y| Luma([if inside(x, y) { 255 } else { 0 }]));
        let out = image::imageops::resize(&image, m, m, image::imageops::FilterType::Triangle);
        let input = FillInput {
            image,
            mask,
            others: GrayImage::new(0, 0),
            rect: [0.0, 0.0, 1.0, 1.0],
            gains: [1.0; 3],
        };
        let done = finish_fill(&input, &out, 1);
        assert!(done.full);
        // Next to the edge (2 to 6 pixels off it) the fill is at the level of its side.
        let (bx, by) =
            ((done.rect[0] * side as f32).round() as u32, (done.rect[1] * side as f32).round() as u32);
        let (mut off, mut n) = (0.0f32, 0.0f32);
        for (px, py, p) in done.picture.enumerate_pixels() {
            let (x, y) = (bx + px, by + py);
            let from_edge = (y as f32 - 300.0 - 0.37 * x as f32).abs() / 1.0f32.hypot(0.37);
            if inside(x, y) && (2.0..6.0).contains(&from_edge) {
                off += (f32::from(p[0]) - level(x as f32, y as f32)).abs();
                n += 1.0;
            }
        }
        assert!(off / n < 9.0, "{} off beside the edge", off / n);
    }

    #[test]
    fn an_edge_the_model_drew_softly_is_rebuilt_from_the_photo() {
        // The scene of the test above, but in the hole the model drew the edge as a blur
        // several cells wide (what it does across a large hole).
        let (side, m) = (1024u32, 256u32);
        let level = |x: f32, y: f32| if y > 300.0 + 0.37 * x { 70.0 } else { 190.0 };
        let grain = super::super::heal::noise_plane(0, 0, side as usize, side as usize, 1.0, 5);
        let image = RgbImage::from_fn(side, side, |x, y| {
            let v = level(x as f32, y as f32) + 6.0 * grain[(y * side + x) as usize];
            Rgb([v.round().clamp(0.0, 255.0) as u8; 3])
        });
        let inside = |x: u32, y: u32| (x as f32 - 512.0).hypot(y as f32 - 490.0) < 150.0;
        let mask = GrayImage::from_fn(side, side, |x, y| Luma([if inside(x, y) { 255 } else { 0 }]));
        let small = image::imageops::resize(&image, m, m, image::imageops::FilterType::Triangle);
        let soft = image::imageops::blur(&small, 3.0);
        let input = FillInput {
            image,
            mask,
            others: GrayImage::new(0, 0),
            rect: [0.0, 0.0, 1.0, 1.0],
            gains: [1.0; 3],
        };
        let hole = hole_cells(&input, m as usize);
        let out = RgbImage::from_fn(m, m, |x, y| {
            if hole[(y * m + x) as usize] { *soft.get_pixel(x, y) } else { *small.get_pixel(x, y) }
        });
        // How far off its side's level the fill is next to the edge (2 to 10 pixels off).
        let beside = |rebuild: bool| {
            let how = Finish { seed: 1, rebuild, ..Finish::default() };
            let done = finish_fill_with(&input, &out, &how);
            let (bx, by) =
                ((done.rect[0] * side as f32).round() as u32, (done.rect[1] * side as f32).round() as u32);
            let (mut off, mut n) = (0.0f32, 0.0f32);
            for (px, py, p) in done.picture.enumerate_pixels() {
                let (x, y) = (bx + px, by + py);
                let from_edge = (y as f32 - 300.0 - 0.37 * x as f32).abs() / 1.0f32.hypot(0.37);
                if inside(x, y) && (2.0..10.0).contains(&from_edge) {
                    off += (f32::from(p[0]) - level(x as f32, y as f32)).abs();
                    n += 1.0;
                }
            }
            off / n
        };
        let (as_drawn, rebuilt) = (beside(false), beside(true));
        // (Measured: 11.7 rebuilt, 41.0 as drawn; the grain alone is about 5.)
        assert!(
            rebuilt < 15.0 && rebuilt < 0.5 * as_drawn,
            "{rebuilt} off beside the edge ({as_drawn} as drawn)"
        );
    }

    #[test]
    fn with_a_depth_map_detail_comes_from_as_far_away() {
        // The same grain everywhere, so looks cannot tell the halves apart; the left half
        // is near, the right far, and the hole is in the left, by the border.
        let m = 128usize;
        let grain = super::super::heal::noise_plane(0, 0, m, m, 1.0, 3);
        let guide: Vec<[f32; 3]> = grain.iter().map(|g| [120.0 + 30.0 * g; 3]).collect();
        let hole: Vec<bool> =
            (0..m * m).map(|i| (30..48).contains(&(i % m)) && (54..74).contains(&(i / m))).collect();
        let depth = GrayImage::from_fn(256, 256, |x, _| Luma([if x < 128 { 200 } else { 50 }]));
        let far = distances([0.0, 0.0, 1.0, 1.0], &depth, &hole, m).expect("there is a map");
        assert!(
            (far.1[64 * m + 40] - 200.0).abs() < 8.0,
            "behind the hole: as around it ({})",
            far.1[64 * m + 40]
        );
        let right = |from: &[(i16, i16)]| {
            (0..m * m).filter(|i| hole[*i] && (i % m) as i16 + from[*i].0 >= 64).count()
        };
        let plain = patch_match(&guide, &hole, &hole, m, 1, None, None).unwrap();
        let by_depth = patch_match(&guide, &hole, &hole, m, 1, Some(&far), None).unwrap();
        assert!(right(&plain) > 20, "by looks alone, from both halves ({})", right(&plain));
        assert_eq!(right(&by_depth), 0, "by depth, from its own half only");
    }

    /// A plain grey photo with a round hole, something dark (`thing`) in the photo, and
    /// the model's picture: the grey, drawn by `fill` inside the hole.
    fn plain_case(
        thing: impl Fn(u32, u32) -> bool,
        fill: impl Fn(u32, u32) -> [u8; 3],
    ) -> (FillInput, RgbImage, Vec<bool>) {
        let (side, m) = (512u32, 256u32);
        let image =
            RgbImage::from_fn(side, side, |x, y| if thing(x, y) { Rgb([30, 60, 30]) } else { Rgb([200; 3]) });
        let mask = GrayImage::from_fn(side, side, |x, y| {
            Luma([if (x as f32 - 256.0).hypot(y as f32 - 256.0) < 100.0 { 255 } else { 0 }])
        });
        let input = FillInput {
            image,
            mask,
            others: GrayImage::new(0, 0),
            rect: [0.0, 0.0, 1.0, 1.0],
            gains: [1.0; 3],
        };
        let hole = hole_cells(&input, m as usize);
        let out = RgbImage::from_fn(m, m, |x, y| {
            if hole[(y * m + x) as usize] { Rgb(fill(x, y)) } else { *input.image.get_pixel(2 * x, 2 * y) }
        });
        (input, out, hole)
    }

    #[test]
    fn something_dark_at_the_border_does_not_colour_the_fill() {
        // A tree under the hole, the hole's lower border in it; the model drew sky.
        let (input, out, hole) = plain_case(|_, y| y > 330, |_, _| [200; 3]);
        let matched = match_border(&input, &out);
        let most = matched
            .enumerate_pixels()
            .filter(|(x, y, _)| hole[(y * 256 + x) as usize])
            .map(|(_, _, p)| (i32::from(p[0]) - 200).abs().max((i32::from(p[1]) - 200).abs()))
            .max()
            .unwrap();
        assert!(most <= 2, "the fill moved by {most} towards the tree");
    }

    #[test]
    fn a_soft_cast_is_taken_out_of_a_fill_and_a_thing_drawn_is_kept() {
        // A greenish cloud in the middle of the fill, fading outward.
        let cloud = |x: u32, y: u32| {
            let d = (x as f32 - 128.0).hypot(y as f32 - 128.0);
            (1.0 - d / 45.0).max(0.0)
        };
        let (input, out, _) = plain_case(
            |_, _| false,
            |x, y| [200 - (14.0 * cloud(x, y)) as u8, 200, 200 - (22.0 * cloud(x, y)) as u8],
        );
        let calm = calm_colour(&input, &out);
        let p = calm.get_pixel(128, 128);
        let spread = i32::from(p[0].max(p[1]).max(p[2])) - i32::from(p[0].min(p[1]).min(p[2]));
        assert!(spread <= 6, "still a cast of {spread} ({p:?}; it was 22)");
        assert_eq!(calm.get_pixel(5, 5), out.get_pixel(5, 5));
        // Something red the model drew there stays red, and something dark its colour.
        for thing in [[230u8, 90, 80], [30, 60, 30]] {
            let (input, out, _) =
                plain_case(|_, _| false, |x, y| if cloud(x, y) > 0.0 { thing } else { [200; 3] });
            let calm = calm_colour(&input, &out);
            let p = calm.get_pixel(128, 128);
            let far = (0..3).map(|c| (i32::from(p[c]) - i32::from(thing[c])).abs()).max().unwrap();
            assert!(far <= 4, "{thing:?} came out as {p:?}");
        }
    }

    #[test]
    fn a_fill_a_shade_off_meets_the_photo_at_its_border() {
        let (side, m) = (1024u32, 256u32);
        let (input, out) = case(side, m);
        let hole = hole_cells(&input, m as usize);
        let inside = |x: u32, y: u32| hole[(y * m + x) as usize];
        // The model drew the hole 20 lighter than the photo is around it.
        let off = RgbImage::from_fn(m, m, |x, y| {
            let v = out.get_pixel(x, y)[0] + if inside(x, y) { 20 } else { 0 };
            Rgb([v, v, v])
        });
        let mean_off = |a: &RgbImage| {
            let (mut sum, mut n) = (0.0f32, 0.0f32);
            for (x, y, p) in a.enumerate_pixels() {
                if inside(x, y) {
                    sum += f32::from(p[0]) - f32::from(out.get_pixel(x, y)[0]);
                    n += 1.0;
                }
            }
            sum / n
        };
        let matched = match_border(&input, &off);
        assert!(mean_off(&matched).abs() < 2.5, "still {} off", mean_off(&matched));
        // Outside the hole nothing changes, and a fill that meets the photo stays as it is.
        assert_eq!(matched.get_pixel(2, 2), off.get_pixel(2, 2));
        let same = match_border(&input, &out);
        assert!(mean_off(&same).abs() < 2.5, "moved by {}", mean_off(&same));
        // Without the matching, the fill is kept a shade off.
        let kept = finish_fill_with(
            &input,
            &off,
            &Finish { seed: 1, border: false, calm: false, ..Finish::default() },
        );
        let done = finish_fill_with(&input, &off, &Finish { seed: 1, ..Finish::default() });
        let (w, h) = (done.picture.width(), done.picture.height());
        let row = |p: &RgbImage| (w / 4..3 * w / 4).map(|x| f32::from(p.get_pixel(x, h / 2)[0])).sum::<f32>();
        assert!(row(&kept.picture) - row(&done.picture) > 10.0 * (w / 2) as f32);
    }

    #[test]
    fn detail_comes_from_the_place_asked_for() {
        // The same grain everywhere: by looks, any place is as good as another.
        let m = 128usize;
        let grain = super::super::heal::noise_plane(0, 0, m, m, 1.0, 3);
        let guide: Vec<[f32; 3]> = grain.iter().map(|g| [120.0 + 4.0 * g; 3]).collect();
        let hole: Vec<bool> =
            (0..m * m).map(|i| (56..72).contains(&(i % m)) && (56..72).contains(&(i / m))).collect();
        let near = |from: &[(i16, i16)], dx: f32, dy: f32| {
            let cells: Vec<usize> = (0..m * m).filter(|i| hole[*i]).collect();
            let n = cells
                .iter()
                .filter(|i| (f32::from(from[**i].0) - dx).hypot(f32::from(from[**i].1) - dy) < 14.0)
                .count();
            n as f32 / cells.len() as f32
        };
        let anywhere = patch_match(&guide, &hole, &hole, m, 1, None, None).unwrap();
        let asked = patch_match(&guide, &hole, &hole, m, 1, None, Some((-36.0, 20.0))).unwrap();
        assert!(near(&anywhere, -36.0, 20.0) < 0.3, "{}", near(&anywhere, -36.0, 20.0));
        assert!(near(&asked, -36.0, 20.0) > 0.75, "{}", near(&asked, -36.0, 20.0));
    }

    #[test]
    fn a_small_fill_is_the_models_picture() {
        let (input, out) = case(400, 256);
        let done = finish_fill(&input, &out, 1);
        assert!(!done.full);
        assert_eq!(done.rect, input.rect);
        assert_eq!(done.picture.width(), 400);
        assert!((done.detail - 0.64).abs() < 1e-6);
    }

    #[test]
    fn nowhere_to_take_from_leaves_the_models_picture() {
        let (mut input, out) = case(1024, 256);
        input.mask = GrayImage::from_pixel(1024, 1024, Luma([255]));
        assert!(!finish_fill(&input, &out, 1).full);
    }
}

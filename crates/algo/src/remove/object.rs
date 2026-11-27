//! Grow a Remove hole over the rest of the object it was painted on.
//!
//! A brush stroke rarely covers an object exactly: a fingertip, an edge or a shadow a few pixels
//! past the stroke stays behind. Every fill (patch-based or the AI model) treats what is left as
//! part of the surroundings and continues it into the hole, which smears a ghost of the object
//! over the fill. [`extend_to_object`] grows the hole, a short way, into the neighbouring pixels
//! whose colours are typical of what the stroke covered and rare in the surroundings.
//!
//! The test is a colour histogram ratio: the hole's pixels against a band of pixels around it. A
//! colour that is several times more frequent under the stroke than around it belongs to the
//! object; a colour common around the hole (the background the stroke spilled onto) does not, so
//! the growth stops at the object's outline. The growth is connected to the hole and never goes
//! farther than a fraction of the hole's thickness, so it can't run away into a large region of
//! similar colour. Thin strokes (a wire, a scratch) are left as painted, and so is a stroke that
//! only crosses an object: when the growth would add more than half the hole, it is dropped.

use super::{dilate, hole_radius};

/// A colour joins when it is at least this many times more frequent in the hole than around it.
const RATIO: f32 = 2.5;

/// The growth goes at most this share of the hole's thickness (its middle-to-edge distance):
/// what a stroke typically misses of an object is a sliver well under its own width.
const REACH_SHARE: (u32, u32) = (2, 3);

/// Holes at most this thick (middle to edge) are precise strokes, over a wire or a scratch, and
/// stay as painted: a thin line drawn across an object is not meant to take the object.
const MIN_RADIUS: u32 = 5;

/// A growth larger than this share of the hole is not a missed sliver but a stroke across part of
/// a larger object, and is dropped.
const MAX_GROWTH: (usize, usize) = (1, 2);

/// Least and most growth, in pixels.
const MIN_REACH: u32 = 4;
const MAX_REACH: u32 = 32;

/// Width of the band around the hole whose colours count as the surroundings, as a multiple of
/// the reach (at least [`MIN_BAND`] pixels).
const BAND_FACTOR: usize = 2;
const MIN_BAND: usize = 8;

/// Histogram bins per channel for `k` colour channels (at most 4 096 bins in all).
fn bins_per_channel(k: usize) -> usize {
    match k {
        1 => 64,
        2 => 32,
        _ => 8,
    }
}

/// How far [`extend_to_object`] may grow a hole of thickness `radius` (see [`hole_radius`]).
pub(super) fn reach(radius: u32) -> u32 {
    (radius.saturating_mul(REACH_SHARE.0) / REACH_SHARE.1).clamp(MIN_REACH, MAX_REACH)
}

/// `hole` grown into the neighbouring pixels that look like what it covers (see the module
/// documentation). `img` is interleaved `w × h × ch` normalised floats whose first `k` channels
/// are colour; with `alpha`, fully transparent pixels count neither as object nor as surroundings
/// and are never added. Returns the hole unchanged when buffers don't match, when
/// there is nothing around the hole, or when nothing qualifies.
pub fn extend_to_object(w: usize, h: usize, ch: usize, k: usize, alpha: Option<usize>, img: &[f32], hole: &[bool]) -> Vec<bool> {
    let n = w.saturating_mul(h);
    let k = k.min(ch).min(4);
    if n == 0 || k == 0 || hole.len() != n || img.len() != n.saturating_mul(ch) {
        return hole.to_vec();
    }
    let radius = hole_radius(w, h, hole);
    if radius <= MIN_RADIUS || radius == u32::MAX {
        return hole.to_vec();
    }
    let reach = reach(radius) as usize;
    let b = bins_per_channel(k);
    let px = |i: usize| img.get(i * ch..i * ch + ch).unwrap_or(&[]);
    let opaque = |i: usize| alpha.is_none_or(|a| px(i).get(a).is_some_and(|v| *v > 0.0));
    let bin = |i: usize| -> Option<usize> {
        let p = px(i);
        let mut idx = 0usize;
        for c in (0..k).rev() {
            let v = *p.get(c)?;
            let q = if v.is_finite() { ((v.clamp(0.0, 1.0) * b as f32) as usize).min(b - 1) } else { 0 };
            idx = idx * b + q;
        }
        Some(idx)
    };

    let band = dilate(w, h, hole, (reach * BAND_FACTOR).max(MIN_BAND));
    let total = b.pow(k as u32);
    let (mut inside, mut around) = (vec![0u32; total], vec![0u32; total]);
    let (mut n_in, mut n_out) = (0u64, 0u64);
    for i in 0..n {
        let (Some(&m), Some(&r)) = (hole.get(i), band.get(i)) else { continue };
        if !r || !opaque(i) {
            continue;
        }
        let Some(j) = bin(i) else { continue };
        let (hist, count) = if m { (&mut inside, &mut n_in) } else { (&mut around, &mut n_out) };
        if let Some(v) = hist.get_mut(j) {
            *v = v.saturating_add(1);
            *count += 1;
        }
    }
    if n_in == 0 || n_out == 0 {
        return hole.to_vec();
    }
    // Which bins are the object's: frequent under the stroke, rare around it. Both histograms are
    // smoothed first, so neighbouring shades (a fingernail next to skin) count together instead
    // of splitting at a bin boundary.
    let (inside, around) = (smooth(&inside, b, k), smooth(&around, b, k));
    let (n_in, n_out) = (n_in as f32, n_out as f32);
    let object: Vec<bool> = inside.iter().zip(&around).map(|(&a, &o)| a > 0.0 && a / n_in > RATIO * ((o + 0.25) / n_out)).collect();

    // Breadth-first from the hole, one ring per step, through qualifying pixels only.
    let mut out = hole.to_vec();
    let mut front: Vec<usize> = (0..n).filter(|&i| hole.get(i).copied().unwrap_or(false)).collect();
    let (in_hole, mut added) = (front.len(), 0usize);
    for _ in 0..reach {
        let mut next = Vec::new();
        for &i in &front {
            let (x, y) = (i % w, i / w);
            for (dx, dy) in [(-1i64, -1i64), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let j = ny as usize * w + nx as usize;
                if out.get(j).copied().unwrap_or(true) || !opaque(j) {
                    continue;
                }
                if bin(j).and_then(|q| object.get(q).copied()).unwrap_or(false)
                    && let Some(v) = out.get_mut(j)
                {
                    *v = true;
                    next.push(j);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        added += next.len();
        if added.saturating_mul(MAX_GROWTH.1) > in_hole.saturating_mul(MAX_GROWTH.0) {
            return hole.to_vec();
        }
        front = next;
    }
    out
}

/// `hist` (`b` bins along each of `k` axes) blurred by a `[1 2 1] / 4` kernel along every axis.
fn smooth(hist: &[u32], b: usize, k: usize) -> Vec<f32> {
    let mut cur: Vec<f32> = hist.iter().map(|v| *v as f32).collect();
    let mut stride = 1usize;
    for _ in 0..k {
        let mut next = vec![0.0f32; cur.len()];
        for (i, o) in next.iter_mut().enumerate() {
            let q = (i / stride) % b;
            let at = |j: Option<usize>| j.and_then(|j| cur.get(j)).copied().unwrap_or(0.0);
            let prev = if q > 0 { at(i.checked_sub(stride)) } else { 0.0 };
            let after = if q + 1 < b { at(i.checked_add(stride)) } else { 0.0 };
            *o = 0.25 * prev + 0.5 * at(Some(i)) + 0.25 * after;
        }
        cur = next;
        stride = stride.saturating_mul(b);
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grey background, a red disc (radius 14 at 40, 30) and a hole that misses its right side.
    fn scene() -> (usize, usize, Vec<f32>, Vec<bool>) {
        let (w, h) = (80, 60);
        let mut img = Vec::with_capacity(w * h * 3);
        for i in 0..w * h {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let disc = (x - 40.0).hypot(y - 30.0) <= 14.0;
            img.extend_from_slice(if disc { &[0.8, 0.15, 0.1] } else { &[0.5, 0.5, 0.5] });
        }
        // The stroke: a disc of radius 15 centred 5 px left, so a crescent of the object stays.
        let hole = (0..w * h).map(|i| ((i % w) as f32 - 35.0).hypot((i / w) as f32 - 30.0) <= 15.0).collect();
        (w, h, img, hole)
    }

    fn red_left(w: usize, img: &[f32], hole: &[bool]) -> usize {
        hole.iter().enumerate().filter(|(i, m)| !**m && img[i * 3] > 0.7 && i % w > 0).count()
    }

    #[test]
    fn the_hole_takes_the_rest_of_the_object_and_none_of_the_background() {
        let (w, h, img, hole) = scene();
        assert!(red_left(w, &img, &hole) > 20, "the stroke leaves part of the disc");
        let grown = extend_to_object(w, h, 3, 3, None, &img, &hole);
        assert_eq!(red_left(w, &img, &grown), 0, "every pixel of the disc is in the hole");
        let grey_taken = grown.iter().zip(&hole).enumerate().filter(|(i, (g, m))| **g && !**m && img[i * 3] < 0.6).count();
        assert_eq!(grey_taken, 0, "the background stays out");
    }

    #[test]
    fn a_hole_over_uniform_background_does_not_grow() {
        let (w, h) = (40, 40);
        let img = vec![0.5f32; w * h * 3];
        let hole: Vec<bool> = (0..w * h).map(|i| (i % w).abs_diff(20) < 5 && (i / w).abs_diff(20) < 5).collect();
        assert_eq!(extend_to_object(w, h, 3, 3, None, &img, &hole), hole);
    }

    #[test]
    fn growth_is_bounded_by_the_reach() {
        // A long red bar; the hole covers its left end only.
        let (w, h) = (200, 20);
        let img: Vec<f32> = (0..w * h).flat_map(|i| if (5..15).contains(&(i / w)) { [0.8, 0.1, 0.1] } else { [0.4, 0.4, 0.4] }).collect();
        let hole: Vec<bool> = (0..w * h).map(|i| (i % w) < 30 && (3..17).contains(&(i / w))).collect();
        let grown = extend_to_object(w, h, 3, 3, None, &img, &hole);
        let right = (0..w * h).filter(|&i| grown[i]).map(|i| i % w).max().unwrap();
        let limit = 30 + reach(hole_radius(w, h, &hole)) as usize;
        assert!(right < limit, "grew to x {right}, limit {limit}");
        assert!(right > 30, "but it grew");
    }

    #[test]
    fn transparent_pixels_are_never_added() {
        let (w, h, img3, hole) = scene();
        let img: Vec<f32> = img3.chunks(3).enumerate().flat_map(|(i, p)| [p[0], p[1], p[2], if i % w > 50 { 0.0 } else { 1.0 }]).collect();
        let grown = extend_to_object(w, h, 4, 3, Some(3), &img, &hole);
        assert!(grown.iter().enumerate().all(|(i, g)| !*g || hole[i] || i % w <= 50));
    }

    #[test]
    fn a_thin_stroke_or_one_across_an_object_stays_as_painted() {
        // A grey field with a red square 40 px wide; a 3 px line (thin) and a 12 px band (thick,
        // but most of the square is outside it) across it.
        let (w, h) = (100usize, 80usize);
        let img: Vec<f32> =
            (0..w * h).flat_map(|i| if (30..70).contains(&(i % w)) && (20..60).contains(&(i / w)) { [0.8, 0.1, 0.1] } else { [0.4, 0.4, 0.4] }).collect();
        for half in [1usize, 6] {
            let hole: Vec<bool> = (0..w * h).map(|i| (i / w).abs_diff(40) <= half && (20..80).contains(&(i % w))).collect();
            assert_eq!(extend_to_object(w, h, 3, 3, None, &img, &hole), hole, "a band ±{half} px");
        }
    }

    #[test]
    fn hostile_sizes_return_the_hole() {
        assert_eq!(extend_to_object(2, 2, 3, 3, None, &[0.5; 3], &[true; 4]), vec![true; 4]);
        assert_eq!(extend_to_object(0, 0, 3, 3, None, &[], &[]), Vec::<bool>::new());
        assert_eq!(extend_to_object(2, 1, 3, 0, None, &[0.5; 6], &[true, false]), vec![true, false]);
        assert_eq!(extend_to_object(2, 1, 3, 3, None, &[f32::NAN; 6], &[true, false]), vec![true, false]);
        assert_eq!(extend_to_object(1, 1, 3, 3, None, &[0.5; 3], &[true]), vec![true], "nothing around");
    }
}

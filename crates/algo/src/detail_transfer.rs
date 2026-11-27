//! Detail transfer: give an upsampled fill back the fine texture of its surroundings.
//!
//! A learned fill (LaMa) runs on a frame of at most 512 pixels, so a large hole comes back
//! upsampled: right in colour and structure, but softer than the photo around it. This adds a
//! high-pass (zero-mean, bounded) layer taken from known *donor* patches near the hole, each
//! chosen for the hole patch whose colour it matches best, blended with overlapping tent weights.
//! Low frequencies (colour, shading, structure) stay the fill's; only grain comes from donors,
//! so nothing of the removed object can come back. Idea after storytold/photocraft#8231.
//!
//! Buffers are interleaved `w × h × k` normalised floats (any colour model), with a `w × h` hole
//! mask; deterministic (coordinate hashing, no RNG state).

use photocraft_raster::{Cancelled, Interrupt};

/// Side of a donor / hole patch, in pixels.
pub const PATCH: usize = 16;
/// Hole patches overlap by half.
const STEP: usize = PATCH / 2;
/// At most this many donor candidates per side of the window (so ≤ 1024 donors).
const GRID: usize = 32;
/// Largest detail amplitude per sample (keeps a donor's specular spark from stamping).
const MAX_DETAIL: f32 = 0.08;
/// RMS colour distance at which a donor stops contributing (different material).
const MATCH: f32 = 0.2;

struct Donor {
    x: usize,
    y: usize,
    mean: Vec<f32>,
    /// `PATCH² × k` zero-mean high-pass samples.
    detail: Vec<f32>,
}

/// Add the surroundings' fine texture to the hole pixels of `filled`.
///
/// `src` is the original window (its hole pixels are never read: donors must be known with
/// their whole blur footprint), `filled` the same window with the hole filled, `scale` how much
/// the fill was upsampled (`1.0`: not at all, so nothing is added; the detail's strength ramps
/// to full at `2.0`). Pixels outside the hole are never changed. Mismatched buffers are a no-op.
#[allow(clippy::too_many_arguments)]
pub fn transfer(w: usize, h: usize, k: usize, src: &[f32], hole: &[bool], filled: &mut [f32], scale: f32, ctl: &Interrupt) -> Result<(), Cancelled> {
    let n = w.saturating_mul(h);
    if k == 0 || hole.len() != n || src.len() != n.saturating_mul(k) || filled.len() != src.len() || !scale.is_finite() {
        return Ok(());
    }
    let strength = (scale - 1.0).clamp(0.0, 1.0);
    let radius = (scale.round() as usize).clamp(1, 6);
    if strength == 0.0 || w < PATCH + 2 * radius + 1 || h < PATCH + 2 * radius + 1 || !hole.iter().any(|m| *m) {
        return Ok(());
    }
    let donors = donors(w, h, k, src, hole, radius, ctl)?;
    if donors.is_empty() {
        return Ok(());
    }

    // One donor per hole patch (grid of STEP), chosen by colour, then a little by distance.
    let (nx, ny) = (w.div_ceil(STEP), h.div_ceil(STEP));
    let mut choice: Vec<Option<(usize, f32, usize, usize)>> = vec![None; nx * ny];
    let mut mean = vec![0.0f32; k];
    for gy in 0..ny {
        ctl.check()?;
        ctl.progress(0.2 + 0.6 * gy as f32 / ny as f32);
        for gx in 0..nx {
            let (x0, y0) = (gx * STEP, gy * STEP);
            let (x1, y1) = ((x0 + PATCH).min(w), (y0 + PATCH).min(h));
            if !(y0..y1).any(|y| hole.get(y * w + x0..y * w + x1).is_some_and(|r| r.iter().any(|m| *m))) {
                continue;
            }
            patch_mean(w, k, filled, (x0, y0, x1, y1), &mut mean);
            let seed = hash((gx as u32).wrapping_mul(0x9e37_79b9) ^ (gy as u32).wrapping_mul(0x85eb_ca6b));
            let mut best = (f32::INFINITY, 0usize, f32::INFINITY);
            for (i, d) in donors.iter().enumerate() {
                let colour = mean.iter().zip(&d.mean).map(|(a, b)| (a - b) * (a - b)).sum::<f32>() / k as f32;
                let dx = x0.abs_diff(d.x) as f32 / w as f32;
                let dy = y0.abs_diff(d.y) as f32 / h as f32;
                // A small hashed jitter breaks ties among equally good donors, so a uniform
                // surface doesn't take the same donor on every patch (a visible lattice).
                let jitter = hash(seed ^ i as u32) as f32 / u32::MAX as f32;
                let score = colour + 0.002 * (dx * dx + dy * dy) + 0.0004 * jitter;
                if score < best.0 {
                    best = (score, i, colour);
                }
            }
            let gain = (1.0 - best.2.sqrt() / MATCH).clamp(0.0, 1.0);
            if gain > 0.0
                && let Some(c) = choice.get_mut(gy * nx + gx)
            {
                // A per-patch phase: the donor's detail is read with a wrap-around offset.
                *c = Some((best.1, gain, seed as usize % PATCH, (seed >> 16) as usize % PATCH));
            }
        }
    }

    // Each hole pixel: the tent-weighted mean of the (up to four) patches over it.
    let mut acc = vec![0.0f32; k];
    for y in 0..h {
        ctl.check()?;
        for x in 0..w {
            if !hole.get(y * w + x).copied().unwrap_or(false) {
                continue;
            }
            acc.iter_mut().for_each(|v| *v = 0.0);
            let mut weight = 0.0f32;
            for gy in (y / STEP).saturating_sub(1)..=(y / STEP).min(ny - 1) {
                for gx in (x / STEP).saturating_sub(1)..=(x / STEP).min(nx - 1) {
                    let Some(&Some((di, gain, px, py))) = choice.get(gy * nx + gx) else { continue };
                    let (lx, ly) = (x - gx * STEP, y - gy * STEP);
                    if lx >= PATCH || ly >= PATCH {
                        continue;
                    }
                    let Some(d) = donors.get(di) else { continue };
                    let t = tent(lx) * tent(ly);
                    let si = (((ly + py) % PATCH) * PATCH + (lx + px) % PATCH) * k;
                    if let Some(s) = d.detail.get(si..si + k) {
                        for (a, v) in acc.iter_mut().zip(s) {
                            *a += v * t * gain;
                        }
                        weight += t;
                    }
                }
            }
            if weight > 0.0
                && let Some(px) = filled.get_mut((y * w + x) * k..(y * w + x + 1) * k)
            {
                for (v, a) in px.iter_mut().zip(&acc) {
                    *v = (*v + strength * a / weight).clamp(0.0, 1.0);
                }
            }
        }
    }
    ctl.progress(1.0);
    Ok(())
}

/// Triangular weight across a patch, flat-topped at 1 over its middle.
fn tent(i: usize) -> f32 {
    ((i + 1).min(PATCH - i) as f32 / STEP as f32).min(1.0)
}

fn hash(mut v: u32) -> u32 {
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb_352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846c_a68b);
    v ^ (v >> 16)
}

fn patch_mean(w: usize, k: usize, buf: &[f32], (x0, y0, x1, y1): (usize, usize, usize, usize), out: &mut [f32]) {
    out.iter_mut().for_each(|v| *v = 0.0);
    let mut count = 0.0f32;
    for y in (y0..y1).step_by(2) {
        for x in (x0..x1).step_by(2) {
            if let Some(px) = buf.get((y * w + x) * k..(y * w + x + 1) * k) {
                for (o, v) in out.iter_mut().zip(px) {
                    *o += v;
                }
                count += 1.0;
            }
        }
    }
    if count > 0.0 {
        out.iter_mut().for_each(|v| *v /= count);
    }
}

/// Known patches on an even grid over the window, each with its zero-mean high-pass (the
/// patch minus its `radius` box blur, bounded). A donor's blur footprint must be fully known.
fn donors(w: usize, h: usize, k: usize, src: &[f32], hole: &[bool], radius: usize, ctl: &Interrupt) -> Result<Vec<Donor>, Cancelled> {
    let foot = PATCH + 2 * radius;
    let (span_x, span_y) = (w - foot, h - foot);
    let stride_x = (span_x / (GRID - 1)).max(STEP);
    let stride_y = (span_y / (GRID - 1)).max(STEP);
    let mut out = Vec::new();
    let mut rows = vec![0.0f32; foot * PATCH * k];
    for fy in (0..=span_y).step_by(stride_y).take(GRID) {
        ctl.check()?;
        ctl.progress(0.2 * fy as f32 / (span_y + 1) as f32);
        for fx in (0..=span_x).step_by(stride_x).take(GRID) {
            let known = (fy..fy + foot).all(|y| hole.get(y * w + fx..y * w + fx + foot).is_some_and(|r| r.iter().all(|m| !*m)));
            if !known {
                continue;
            }
            // Separable box blur over the footprint: horizontal sums into `rows`, then vertical.
            let taps = (2 * radius + 1) as f32;
            for ry in 0..foot {
                for px in 0..PATCH {
                    for c in 0..k {
                        let mut s = 0.0;
                        for t in 0..=2 * radius {
                            s += src.get(((fy + ry) * w + fx + px + t) * k + c).copied().unwrap_or(0.0);
                        }
                        if let Some(r) = rows.get_mut((ry * PATCH + px) * k + c) {
                            *r = s / taps;
                        }
                    }
                }
            }
            let (x, y) = (fx + radius, fy + radius);
            let mut detail = vec![0.0f32; PATCH * PATCH * k];
            let mut dc = vec![0.0f32; k];
            for py in 0..PATCH {
                for px in 0..PATCH {
                    for c in 0..k {
                        let mut s = 0.0;
                        for t in 0..=2 * radius {
                            s += rows.get(((py + t) * PATCH + px) * k + c).copied().unwrap_or(0.0);
                        }
                        let v = src.get(((y + py) * w + x + px) * k + c).copied().unwrap_or(0.0);
                        let d = (v - s / taps).clamp(-MAX_DETAIL, MAX_DETAIL);
                        if let Some(o) = detail.get_mut((py * PATCH + px) * k + c) {
                            *o = d;
                        }
                        if let Some(m) = dc.get_mut(c) {
                            *m += d;
                        }
                    }
                }
            }
            let area = (PATCH * PATCH) as f32;
            for (i, v) in detail.iter_mut().enumerate() {
                *v -= dc.get(i % k).copied().unwrap_or(0.0) / area;
            }
            let mut mean = vec![0.0f32; k];
            patch_mean(w, k, src, (x, y, x + PATCH, y + PATCH), &mut mean);
            out.push(Donor { x, y, mean, detail });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grey checkerboard texture around a 32² hole; the fill is a flat 0.5.
    fn fixture(w: usize) -> (Vec<f32>, Vec<bool>, Vec<f32>) {
        let mut src = vec![0.0; w * w * 3];
        let mut hole = vec![false; w * w];
        for y in 0..w {
            for x in 0..w {
                let inside = (w / 3..w / 3 + 32).contains(&x) && (w / 3..w / 3 + 32).contains(&y);
                hole[y * w + x] = inside;
                let v = if inside { 1.0 } else { 0.5 + if (x + y) % 2 == 0 { 0.04 } else { -0.04 } };
                src[(y * w + x) * 3..(y * w + x) * 3 + 3].fill(v);
            }
        }
        (src, hole, vec![0.5; w * w * 3])
    }

    #[test]
    fn adds_texture_only_inside_the_hole_without_shifting_its_level() {
        let w = 96;
        let (src, hole, mut filled) = fixture(w);
        transfer(w, w, 3, &src, &hole, &mut filled, 3.0, &Interrupt::NONE).unwrap();
        let (mut energy, mut mean) = (0.0f32, 0.0f32);
        for (i, px) in filled.as_chunks::<3>().0.iter().enumerate() {
            if hole[i] {
                energy += (px[0] - 0.5).abs();
                mean += px[0] - 0.5;
            } else {
                assert_eq!(*px, [0.5; 3], "known pixels never change");
            }
        }
        assert!(energy / 1024.0 > 0.01, "texture arrives: {energy}");
        assert!(mean.abs() / 1024.0 < 0.002, "no level shift: {mean}");
    }

    #[test]
    fn the_removed_object_never_leaks_in() {
        // The hole's own pixels (1.0) must not matter: changing them changes nothing.
        let w = 96;
        let (mut src, hole, mut a) = fixture(w);
        transfer(w, w, 3, &src, &hole, &mut a, 3.0, &Interrupt::NONE).unwrap();
        for (i, px) in src.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            if hole[i] {
                px.fill(0.0);
            }
        }
        let mut b = vec![0.5; a.len()];
        transfer(w, w, 3, &src, &hole, &mut b, 3.0, &Interrupt::NONE).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn no_upsampling_different_material_or_bad_buffers_change_nothing() {
        let w = 96;
        let (src, hole, filled) = fixture(w);
        let mut f = filled.clone();
        transfer(w, w, 3, &src, &hole, &mut f, 1.0, &Interrupt::NONE).unwrap();
        assert_eq!(f, filled, "scale 1: the fill was not upsampled");
        // A fill far from the surroundings' colour (sky vs ground) takes no texture.
        let mut dark = vec![0.05; filled.len()];
        transfer(w, w, 3, &src, &hole, &mut dark, 3.0, &Interrupt::NONE).unwrap();
        assert!(dark.iter().all(|v| *v == 0.05));
        // Mismatched sizes, k = 0, NaN scale and a tiny window are no-ops, never panics.
        let mut f = filled.clone();
        transfer(w, w, 3, &src[..10], &hole, &mut f, 3.0, &Interrupt::NONE).unwrap();
        transfer(w, w, 0, &src, &hole, &mut f, 3.0, &Interrupt::NONE).unwrap();
        transfer(w, w, 3, &src, &hole, &mut f, f32::NAN, &Interrupt::NONE).unwrap();
        transfer(4, 4, 1, &[0.5; 16], &[true; 16], &mut [0.5; 16], 3.0, &Interrupt::NONE).unwrap();
        assert_eq!(f, filled);
    }

    #[test]
    fn single_channel_and_an_all_hole_window_work() {
        let w = 64;
        let src: Vec<f32> = (0..w * w).map(|i| 0.4 + (hash(i as u32) % 100) as f32 * 0.002).collect();
        let hole: Vec<bool> = (0..w * w).map(|i| (20..44).contains(&(i % w)) && (20..44).contains(&(i / w))).collect();
        let mut f = vec![0.5; w * w];
        transfer(w, w, 1, &src, &hole, &mut f, 2.5, &Interrupt::NONE).unwrap();
        assert!(f.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        let mut g = vec![0.5; w * w];
        transfer(w, w, 1, &src, &vec![true; w * w], &mut g, 2.5, &Interrupt::NONE).unwrap();
        assert!(g.iter().all(|v| *v == 0.5), "no donors: nothing to add");
    }

    #[test]
    fn cancelling_stops_it() {
        let w = 96;
        let (src, hole, mut f) = fixture(w);
        let cancel = || true;
        assert!(transfer(w, w, 3, &src, &hole, &mut f, 3.0, &Interrupt::cancel_only(&cancel)).is_err());
    }
}

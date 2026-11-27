//! The Remove tool's AI fill: the hole is completed by LaMa ([`photocraft_matting::inpaint`])
//! instead of patch-based completion. `"backend"` is Photoshop's *Mode*: `"auto"` uses the model
//! when its weights are installed and the hole is more than a thin line (thin strokes over wires
//! and dust are what patch-based completion does best, and fast), `"model"` (*Generative AI On*)
//! always uses it, `"classical"` (*Generative AI Off*) never does.
//!
//! The model sees a fixed 512×512 frame. Its window is the hole plus context: at least a frame's
//! worth around a small hole, a fifth of the hole's size each side around a large one, so a large
//! hole loses as little resolution as possible. The window is box-averaged down until its longer
//! side fits (never up), padded by repeating its edges, filled, then:
//!
//! 1. **Seamless level match.** Where the network's output and the input disagree just outside
//!    the hole, that difference is diffused into the hole (a membrane solution, in the model's
//!    frame), so the fill meets its surroundings without a step, even when the drift differs
//!    from one side of the hole to the other.
//! 2. **Upsampling** back to the window, bilinear, hole pixels only.
//! 3. **Detail transfer** ([`photocraft_algo::detail_transfer`]): when the frame was downscaled,
//!    the surroundings' fine grain is added back, so a large fill is not softer than the photo.
//!
//! RGB and Grayscale at any depth, values within `[0, 1]`; other colour models and HDR answer an
//! error (`"auto"` then falls back to the classical fill). A hole's alpha takes the mean alpha
//! just outside it.

use photocraft_color::{ColorMode, PixelFormat};
use photocraft_matting::inpaint::{InpaintStage, LAMA_SIDE, inpaint_with_progress};

use crate::jobs::JobCtx;
use crate::matting_cmds::Backend;
use crate::{EngineError, Result};

const CMD: &str = "paint.remove";

/// Smallest context the model should see: a small hole's window grows to this side.
const CONTEXT: i32 = LAMA_SIDE as i32;

/// Context around a large hole, each side, as a fraction of the hole's larger side.
const CONTEXT_FRACTION: f64 = 0.2;

/// Least context around any hole, each side, in pixels.
const MIN_MARGIN: i32 = 24;

/// `"auto"` keeps the classical fill for holes at most this thick from their middle to their
/// edge (in pixels, after the hole's growth and the brush's soft edge): wires, hairs, dust, about
/// what a brush under 10 px wide paints.
pub(super) const THIN: u32 = 8;

/// Largest level correction, per channel (a bigger drift means the ring itself is unreliable).
const MAX_SHIFT: f32 = 0.15;

/// Whether the removal should try the model.
pub(super) fn wants(backend: Backend) -> bool {
    match backend {
        Backend::Classical => false,
        Backend::Model => true,
        // Unit tests check the classical fill whatever the machine has installed.
        Backend::Auto => !cfg!(test) && photocraft_matting::inpaint::installed(),
    }
}

/// The margin the model's window takes around a hole whose larger side is `ext` pixels.
pub(super) fn margin(ext: u32) -> i32 {
    let ext = i32::try_from(ext).unwrap_or(i32::MAX);
    let small = (CONTEXT.saturating_sub(ext)) / 2;
    let large = (f64::from(ext) * CONTEXT_FRACTION).round().min(f64::from(i32::MAX)) as i32;
    small.max(large).max(MIN_MARGIN)
}

/// Colour channels the model can read for `fmt`: 3 for RGB, 1 for Grayscale.
pub(super) fn colours(fmt: &PixelFormat) -> Option<usize> {
    match fmt.mode {
        ColorMode::Rgb => Some(3),
        ColorMode::Grayscale => Some(1),
        _ => None,
    }
}

fn err(msg: impl Into<String>) -> EngineError {
    EngineError::Other(format!("{CMD}: {}", msg.into()))
}

/// Fill `hole` in the `w × h × ch` buffer `img` (format `fmt`) with the model. Returns the whole
/// buffer, unchanged outside the hole.
#[allow(clippy::too_many_arguments)]
pub(super) fn fill(w: usize, h: usize, fmt: &PixelFormat, ch: usize, img: &[f32], hole: &[bool], ctx: &JobCtx) -> Result<Vec<f32>> {
    let n = w.checked_mul(h).ok_or_else(|| err("the window is too large"))?;
    if n == 0 || hole.len() != n || img.len() != n.saturating_mul(ch) {
        return Err(err("internal error: the window and the hole don't match"));
    }
    let k = colours(fmt).ok_or_else(|| err(format!("the AI fill reads RGB and Grayscale documents, not {:?}", fmt.mode)))?;
    if ch < k {
        return Err(err("internal error: fewer channels than the colour model has"));
    }
    if img.chunks_exact(ch).any(|px| px.iter().take(k).any(|v| !v.is_finite() || *v > 1.001 || *v < -0.001)) {
        return Err(err("the AI fill needs values within 0..1 (this 32-bit image has HDR values)"));
    }
    let alpha = photocraft_paint::retouch::alpha_index(fmt).filter(|a| *a < ch);
    let rgb_at = |i: usize| rgb(img, ch, k, i);

    // Box-average down so the longer side fits the frame (never up).
    let scale = (w.max(h) as f32 / LAMA_SIDE as f32).max(1.0);
    let dw = ((w as f32 / scale).ceil() as usize).clamp(1, LAMA_SIDE);
    let dh = ((h as f32 / scale).ceil() as usize).clamp(1, LAMA_SIDE);
    let (small, small_hole) = downscale(w, h, (dw, dh), &rgb_at, hole);
    ctx.check()?;

    // The frame: the small window top-left, its edges repeated into the padding (never a hole).
    let side = LAMA_SIDE;
    let mut frame = vec![0.0f32; side * side * 3];
    let mut mask = vec![0.0f32; side * side];
    for y in 0..side {
        let sy = y.min(dh - 1);
        for x in 0..side {
            let sx = x.min(dw - 1);
            let (i, j) = (y * side + x, sy * dw + sx);
            if let (Some(o), Some(s)) = (frame.get_mut(i * 3..i * 3 + 3), small.get(j * 3..j * 3 + 3)) {
                o.copy_from_slice(s);
            }
            if x < dw
                && y < dh
                && small_hole.get(j).copied().unwrap_or(false)
                && let Some(m) = mask.get_mut(i)
            {
                *m = 1.0;
            }
        }
    }

    let mut stage = |st: InpaintStage| -> std::result::Result<(), ()> {
        if ctx.cancelled() {
            return Err(());
        }
        let (f, msg) = match st {
            InpaintStage::CheckingModel => (0.02, "Looking for the model"),
            InpaintStage::LoadingModel => (0.05, "Loading the AI model"),
            InpaintStage::Inference => (0.15, "Removing (AI)"),
        };
        ctx.progress(f, msg);
        Ok(())
    };
    let run = inpaint_with_progress(&frame, &mask, &mut stage).map_err(|e| match e {
        photocraft_matting::MattingError::Cancelled => EngineError::Cancelled,
        e => err(e.to_string()),
    })?;
    ctx.check()?;

    // 1. Seamless level match: input − output where both are known, diffused into the hole.
    let mut diff = vec![0.0f32; dw * dh * 3];
    for (j, d) in diff.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (dx, dy) = (j % dw, j / dw);
        let fi = dy * side + dx;
        if !small_hole.get(j).copied().unwrap_or(true)
            && let (Some(a), Some(b)) = (small.get(j * 3..j * 3 + 3), run.rgb.get(fi * 3..fi * 3 + 3))
        {
            for c in 0..3 {
                d[c] = (a[c] - b[c]).clamp(-MAX_SHIFT, MAX_SHIFT);
            }
        }
    }
    let shift = if small_hole.iter().all(|m| *m) {
        diff
    } else {
        ctx.stage(0.75, 0.8, "Blending the fill", |ctl| photocraft_algo::poisson::membrane_fill_with(dw, dh, 3, &diff, &small_hole, ctl))
            .map_err(|_| EngineError::Cancelled)?
    };

    // 2. Back up to the window, hole pixels only, as `k` colour channels.
    let at = |buf: &[f32], stride: usize, x: usize, y: usize, c: usize| buf.get((y * stride + x) * 3 + c).copied().unwrap_or(0.0);
    let (sx, sy) = (w as f32 / dw as f32, h as f32 / dh as f32);
    let (mx, my) = ((dw - 1) as f32, (dh - 1) as f32);
    let mut src_k = vec![0.0f32; n * k];
    let mut filled_k = vec![0.0f32; n * k];
    for i in 0..n {
        let p = rgb_at(i);
        let Some(s) = src_k.get_mut(i * k..(i + 1) * k) else { continue };
        if k == 3 {
            s.copy_from_slice(&p);
        } else if let Some(g) = s.first_mut() {
            *g = p[0];
        }
        let mut v = p;
        if hole.get(i).copied().unwrap_or(false) {
            let (x, y) = (i % w, i / w);
            let fx = ((x as f32 + 0.5) / sx - 0.5).clamp(0.0, mx);
            let fy = ((y as f32 + 0.5) / sy - 0.5).clamp(0.0, my);
            let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
            let (x1, y1) = ((x0 + 1).min(dw - 1), (y0 + 1).min(dh - 1));
            let (wx, wy) = (fx - x0 as f32, fy - y0 as f32);
            let bilinear = |buf: &[f32], stride: usize, c: usize| {
                let top = at(buf, stride, x0, y0, c) * (1.0 - wx) + at(buf, stride, x1, y0, c) * wx;
                let bottom = at(buf, stride, x0, y1, c) * (1.0 - wx) + at(buf, stride, x1, y1, c) * wx;
                top * (1.0 - wy) + bottom * wy
            };
            for (c, o) in v.iter_mut().enumerate() {
                *o = (bilinear(&run.rgb, side, c) + bilinear(&shift, dw, c)).clamp(0.0, 1.0);
            }
        }
        let Some(f) = filled_k.get_mut(i * k..(i + 1) * k) else { continue };
        if k == 3 {
            f.copy_from_slice(&v);
        } else if let Some(g) = f.first_mut() {
            *g = (v[0] + v[1] + v[2]) / 3.0;
        }
    }
    ctx.check()?;

    // 3. The surroundings' grain, when the frame was downscaled.
    ctx.stage(0.8, 0.98, "Restoring detail", |ctl| photocraft_algo::detail_transfer::transfer(w, h, k, &src_k, hole, &mut filled_k, scale, ctl))
        .map_err(|_| EngineError::Cancelled)?;

    let mut out = img.to_vec();
    for (i, m) in hole.iter().enumerate() {
        if !*m {
            continue;
        }
        if let (Some(px), Some(f)) = (out.get_mut(i * ch..i * ch + k), filled_k.get(i * k..(i + 1) * k)) {
            px.copy_from_slice(f);
        }
    }

    if let Some(a) = alpha {
        fill_alpha(w, h, ch, a, hole, &mut out);
    }
    ctx.progress(1.0, "");
    Ok(out)
}

/// Pixel `i` of an interleaved `ch`-channel buffer with `k` colour channels, as RGB (grey
/// repeated).
fn rgb(img: &[f32], ch: usize, k: usize, i: usize) -> [f32; 3] {
    match img.get(i * ch..i * ch + k).unwrap_or(&[]) {
        [r, g, b] => [*r, *g, *b],
        [v] => [*v; 3],
        _ => [0.0; 3],
    }
}

/// The `w × h` window box-averaged to `dw × dh` RGB, and where the hole touches each cell.
fn downscale(w: usize, h: usize, (dw, dh): (usize, usize), rgb_at: &dyn Fn(usize) -> [f32; 3], hole: &[bool]) -> (Vec<f32>, Vec<bool>) {
    let span = |d: usize, dn: usize, n: usize| -> (usize, usize) {
        let a = d * n / dn;
        let b = ((d + 1) * n / dn).max(a + 1).min(n);
        (a.min(n.saturating_sub(1)), b)
    };
    let mut small = vec![0.0f32; dw * dh * 3];
    let mut small_hole = vec![false; dw * dh];
    for dy in 0..dh {
        let (y0, y1) = span(dy, dh, h);
        for dx in 0..dw {
            let (x0, x1) = span(dx, dw, w);
            let (mut acc, mut cnt, mut any) = ([0.0f32; 3], 0.0f32, false);
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = y * w + x;
                    let p = rgb_at(i);
                    acc = [acc[0] + p[0], acc[1] + p[1], acc[2] + p[2]];
                    cnt += 1.0;
                    any |= hole.get(i).copied().unwrap_or(false);
                }
            }
            let j = dy * dw + dx;
            if cnt > 0.0
                && let Some(o) = small.get_mut(j * 3..j * 3 + 3)
            {
                o.copy_from_slice(&[acc[0] / cnt, acc[1] / cnt, acc[2] / cnt]);
            }
            if let Some(m) = small_hole.get_mut(j) {
                *m = any;
            }
        }
    }
    (small, small_hole)
}

/// The hole's alpha (channel `a`): the mean alpha just outside it (opaque when there is none).
pub(super) fn fill_alpha(w: usize, h: usize, ch: usize, a: usize, hole: &[bool], out: &mut [f32]) {
    let around = photocraft_algo::remove::dilate(w, h, hole, 3);
    let (mut sum, mut cnt) = (0.0f32, 0.0f32);
    for (i, (r, m)) in around.iter().zip(hole).enumerate() {
        if *r && !*m {
            sum += out.get(i * ch + a).copied().unwrap_or(1.0);
            cnt += 1.0;
        }
    }
    let fill_a = if cnt > 0.0 { (sum / cnt).clamp(0.0, 1.0) } else { 1.0 };
    for (i, m) in hole.iter().enumerate() {
        if *m && let Some(v) = out.get_mut(i * ch + a) {
            *v = fill_a;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::SampleType;

    #[test]
    fn auto_never_picks_the_model_in_unit_tests() {
        assert!(!wants(Backend::Auto));
        assert!(!wants(Backend::Classical));
        assert!(wants(Backend::Model));
    }

    #[test]
    fn small_holes_get_a_frame_of_context_and_large_ones_a_fifth() {
        assert_eq!(margin(12), (512 - 12) / 2);
        assert_eq!(margin(2000), 400);
        assert_eq!(margin(500), MIN_MARGIN.max(100));
        assert!(margin(u32::MAX) > 0, "no overflow");
    }

    #[test]
    fn other_colour_models_and_hdr_are_errors_not_panics() {
        let ctx = JobCtx::new();
        let cmyk = PixelFormat { mode: ColorMode::Cmyk, sample: SampleType::U8, alpha: false };
        let e = fill(2, 2, &cmyk, 4, &[0.5; 16], &[true, false, false, false], &ctx).unwrap_err();
        assert!(e.to_string().contains("RGB and Grayscale"), "{e}");
        let rgb = PixelFormat { mode: ColorMode::Rgb, sample: SampleType::F32, alpha: false };
        let e = fill(2, 1, &rgb, 3, &[0.5, 0.5, 4.0, 0.5, 0.5, 0.5], &[true, false], &ctx).unwrap_err();
        assert!(e.to_string().contains("HDR"), "{e}");
        // Mismatched buffers and an empty window answer an error too.
        assert!(fill(2, 2, &rgb, 3, &[0.5; 3], &[true; 4], &ctx).is_err());
        assert!(fill(0, 0, &rgb, 3, &[], &[], &ctx).is_err());
    }
}

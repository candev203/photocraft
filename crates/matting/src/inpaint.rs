//! LaMa object removal (inpainting) on ONNX Runtime.
//!
//! The model is the `big-lama` network ([advimman/lama](https://github.com/advimman/lama),
//! Apache-2.0) in the fixed 512×512 ONNX export `lama_fp32.onnx` from
//! [Carve/LaMa-ONNX](https://huggingface.co/Carve/LaMa-ONNX) (Apache-2.0). Weights are never
//! shipped: the user places the file in a `models/inpaint/` folder (see [`model_candidates`]).
//!
//! This module only runs the network on a prepared 512×512 frame; cropping the document,
//! resampling, colour matching and blending the fill back belong to the caller (the engine's
//! Remove command), which knows the document's colour model and depth.
//!
//! Contract of the export: input `image` is `1×3×512×512` RGB in `[0, 1]`, input `mask` is
//! `1×1×512×512` with 1 where pixels are to be filled; the output is `1×3×512×512` RGB in
//! `[0, 255]` (some exports emit `[0, 1]`; both are accepted).

use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::Instant,
};

use crate::{
    error::{MattingError, Result},
    session::{DevicePref, ModelVariant, build_session, model_roots},
};

/// Side of the square frame the network takes.
pub const LAMA_SIDE: usize = 512;

/// File names probed under each `models/inpaint/` root.
const FILE_NAMES: &[&str] = &["lama_fp32.onnx", "lama.onnx"];

/// Every path searched for the weights, in order.
pub fn model_candidates() -> Vec<PathBuf> {
    let roots = model_roots("inpaint");
    FILE_NAMES.iter().flat_map(|n| roots.iter().map(move |r| r.join(n))).collect()
}

/// True when the weights are installed (a file probe; nothing is loaded).
pub fn installed() -> bool {
    model_candidates().iter().any(|p| p.is_file())
}

/// A stage of an [`inpaint_with_progress`] run, reported so a caller can show progress and
/// cancel at the boundaries (ONNX Runtime offers no interrupt inside a session build or a run).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InpaintStage {
    /// Looking for the weights and a cached session.
    CheckingModel,
    /// Building a session (first run in this process).
    LoadingModel,
    /// The forward pass.
    Inference,
}

/// What one run returns.
#[derive(Debug, Clone)]
pub struct InpaintResult {
    /// `LAMA_SIDE × LAMA_SIDE × 3` interleaved RGB in `[0, 1]`.
    pub rgb: Vec<f32>,
    /// Which execution provider served the run (`"CPU"`, `"DirectML"`, `"OpenVINO"`).
    pub provider: String,
    /// Wall-clock milliseconds, session build included.
    pub ms: u128,
}

struct Cached {
    path: PathBuf,
    session: ort::session::Session,
    provider: String,
}

static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<Cached>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Drop the cached session (application shutdown).
pub fn release() {
    if let Some(c) = CACHE.get()
        && let Ok(mut g) = c.lock()
    {
        *g = None;
    }
}

fn find_model() -> Result<PathBuf> {
    let searched = model_candidates();
    searched
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .ok_or_else(|| MattingError::InpaintModelNotFound { searched: searched.iter().map(|p| p.display().to_string()).collect() })
}

fn report(stage: InpaintStage, cb: &mut dyn FnMut(InpaintStage) -> std::result::Result<(), ()>) -> Result<()> {
    cb(stage).map_err(|_| MattingError::Cancelled)
}

/// Fill the masked pixels of a 512×512 frame.
///
/// `rgb` is `LAMA_SIDE² × 3` interleaved RGB in `[0, 1]` (values outside are clamped), `mask` is
/// `LAMA_SIDE²` values where `> 0.5` marks a pixel to fill. Returns the network's whole frame;
/// the caller keeps only the masked part.
pub fn inpaint_with_progress(rgb: &[f32], mask: &[f32], stage: &mut dyn FnMut(InpaintStage) -> std::result::Result<(), ()>) -> Result<InpaintResult> {
    let start = Instant::now();
    let n = LAMA_SIDE * LAMA_SIDE;
    if rgb.len() != n * 3 {
        return Err(MattingError::BadBuffer { expected: n * 3, got: rgb.len(), width: LAMA_SIDE as u32, height: LAMA_SIDE as u32, channels: 3 });
    }
    if mask.len() != n {
        return Err(MattingError::BadBuffer { expected: n, got: mask.len(), width: LAMA_SIDE as u32, height: LAMA_SIDE as u32, channels: 1 });
    }
    report(InpaintStage::CheckingModel, stage)?;
    let path = find_model()?;

    // NCHW planes; the mask is binarised as the network was trained on.
    let mut image = vec![0.0f32; n * 3];
    for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
        for (c, v) in px.iter().enumerate() {
            if let Some(o) = image.get_mut(c * n + i) {
                *o = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
            }
        }
    }
    let holes: Vec<f32> = mask.iter().map(|m| if *m > 0.5 { 1.0 } else { 0.0 }).collect();

    let mut guard = cache().lock().map_err(|_| MattingError::Session("inpaint cache poisoned".to_owned()))?;
    if guard.as_ref().is_none_or(|c| c.path != path) {
        report(InpaintStage::LoadingModel, stage)?;
        let (session, provider, _) = build_session(&path, ModelVariant::General, DevicePref::Auto)?;
        *guard = Some(Cached { path: path.clone(), session, provider });
    }
    report(InpaintStage::Inference, stage)?;
    let planes = match guard.as_mut().map(|c| run_frame(&mut c.session, &image, &holes)) {
        Some(Ok(planes)) => planes,
        // A GPU provider (DirectML) can build the session and still fail to run the network:
        // retry once on the CPU, which runs every operator of the export.
        Some(Err(gpu_err)) if guard.as_ref().is_some_and(|c| c.provider != "CPU") => {
            log::warn!("[inpaint] the GPU run failed ({gpu_err}); retrying on the CPU");
            *guard = None;
            report(InpaintStage::LoadingModel, stage)?;
            let (session, provider, _) = build_session(&path, ModelVariant::General, DevicePref::Cpu)?;
            let c = guard.insert(Cached { path: path.clone(), session, provider });
            report(InpaintStage::Inference, stage)?;
            run_frame(&mut c.session, &image, &holes).map_err(|e| MattingError::Inference(format!("{e} (GPU: {gpu_err})")))?
        }
        Some(Err(e)) => return Err(e),
        None => return Err(MattingError::Session("inpaint cache empty after fill".to_owned())),
    };
    let provider = guard.as_ref().map(|c| c.provider.clone()).unwrap_or_default();
    if planes.len() != n * 3 {
        return Err(MattingError::Inference(format!("unexpected output: {} samples, expected {}", planes.len(), n * 3)));
    }
    let max = planes.iter().copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
    let scale = if max > 1.5 { 1.0 / 255.0 } else { 1.0 };
    let mut out = vec![0.0f32; n * 3];
    for (i, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        for (c, o) in px.iter_mut().enumerate() {
            let v = planes.get(c * n + i).copied().unwrap_or(0.0) * scale;
            *o = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        }
    }
    Ok(InpaintResult { rgb: out, provider, ms: start.elapsed().as_millis() })
}

/// One forward pass over prepared NCHW planes; returns the output planes.
fn run_frame(session: &mut ort::session::Session, image: &[f32], holes: &[f32]) -> Result<Vec<f32>> {
    let side = LAMA_SIDE;
    // Feed the inputs by name when the export names them, else in the documented order.
    let names: Vec<String> = session.inputs().iter().map(|o| o.name().to_owned()).collect();
    let mask_first = names.first().is_some_and(|n| n.to_ascii_lowercase().contains("mask"));
    let img_t = ort::value::Tensor::from_array(([1usize, 3, side, side], image.to_vec().into_boxed_slice())).map_err(|e| MattingError::Inference(e.to_string()))?;
    let mask_t = ort::value::Tensor::from_array(([1usize, 1, side, side], holes.to_vec().into_boxed_slice())).map_err(|e| MattingError::Inference(e.to_string()))?;
    let outputs = if mask_first { session.run(ort::inputs![mask_t, img_t]) } else { session.run(ort::inputs![img_t, mask_t]) }
        .map_err(|e| MattingError::Inference(e.to_string()))?;
    if outputs.len() == 0 {
        return Err(MattingError::Inference("model returned no outputs".to_owned()));
    }
    let (_, data) = outputs[0].try_extract_tensor::<f32>().map_err(|e| MattingError::Inference(e.to_string()))?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_name_the_lama_export() {
        assert!(model_candidates().iter().any(|p| p.ends_with("inpaint/lama_fp32.onnx")));
    }

    #[test]
    fn bad_buffers_are_errors_not_panics() {
        let e = inpaint_with_progress(&[0.0; 3], &[0.0; LAMA_SIDE * LAMA_SIDE], &mut |_| Ok(())).unwrap_err();
        assert!(matches!(e, MattingError::BadBuffer { channels: 3, .. }), "{e}");
        let e = inpaint_with_progress(&vec![0.0; LAMA_SIDE * LAMA_SIDE * 3], &[1.0; 7], &mut |_| Ok(())).unwrap_err();
        assert!(matches!(e, MattingError::BadBuffer { channels: 1, .. }), "{e}");
    }

    /// Runs the installed model (`cargo test -p photocraft-matting -- --ignored`): a hole in a
    /// smooth horizontal gradient comes back close to the gradient.
    #[test]
    #[ignore = "needs ONNX Runtime and lama_fp32.onnx installed"]
    fn fills_a_gradient_hole_with_the_gradient() {
        let s = LAMA_SIDE;
        let mut rgb = vec![0.0f32; s * s * 3];
        let mut mask = vec![0.0f32; s * s];
        for y in 0..s {
            for x in 0..s {
                let i = y * s + x;
                let g = x as f32 / s as f32;
                rgb[i * 3..i * 3 + 3].copy_from_slice(&[g, 0.3, 1.0 - g]);
                if (200..312).contains(&x) && (200..312).contains(&y) {
                    mask[i] = 1.0;
                    rgb[i * 3..i * 3 + 3].copy_from_slice(&[1.0, 0.0, 1.0]);
                }
            }
        }
        let r = inpaint_with_progress(&rgb, &mask, &mut |_| Ok(())).unwrap();
        let mut err = 0.0f32;
        let mut count = 0.0f32;
        for y in 200..312 {
            for x in 200..312 {
                let i = y * s + x;
                let g = x as f32 / s as f32;
                err += (r.rgb[i * 3] - g).abs() + (r.rgb[i * 3 + 1] - 0.3).abs() + (r.rgb[i * 3 + 2] - (1.0 - g)).abs();
                count += 3.0;
            }
        }
        let mean = err / count;
        eprintln!("provider {} in {} ms, mean error {mean:.4}", r.provider, r.ms);
        assert!(mean < 0.05, "mean error {mean}");
    }

    #[test]
    fn cancel_before_the_model_loads() {
        let n = LAMA_SIDE * LAMA_SIDE;
        let e = inpaint_with_progress(&vec![0.5; n * 3], &vec![0.0; n], &mut |_| Err(())).unwrap_err();
        assert!(matches!(e, MattingError::Cancelled), "{e}");
    }
}

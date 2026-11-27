//! Builds the compositor without blocking the UI's first document refresh.
//!
//! The pipelines plain layers draw with come first; the compositor is handed over as soon as they
//! are built, and the rest are built after it (FXC on DX12 compiles about thirty one at a time,
//! about 8 s, during which every document used to draw on the CPU). A refresh that needs one
//! still missing draws on the CPU meanwhile ([`photocraft_gpu::PIPELINES_WARMING`]).
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) enum BuildState {
    #[default]
    NotStarted,
    Building,
    Ready(Box<photocraft_gpu::Compositor>),
    Failed(photocraft_gpu::Unsupported),
    Adopted,
}

pub(super) type Slot = Arc<Mutex<BuildState>>;
pub(super) type Completion = Arc<Mutex<Option<Result<(), (String, bool)>>>>;
/// Set whenever the build makes progress (the compositor is handed over, another pipeline is
/// built); the app then moves documents drawn on the CPU meanwhile back to the GPU.
pub(super) type Progress = Arc<AtomicBool>;

/// A failed build: what the canvas falls back with, and the completion the app records.
#[cfg(not(target_arch = "wasm32"))]
fn failed(error: photocraft_gpu::BuildFailure) -> (BuildState, Result<(), (String, bool)>) {
    let deterministic = error.kind == photocraft_gpu::BuildFailureKind::DeterministicShaderCompilation;
    (BuildState::Failed(photocraft_gpu::Unsupported(error.message.clone())), Err((error.message, deterministic)))
}

#[cfg(not(target_arch = "wasm32"))]
fn panicked() -> (BuildState, Result<(), (String, bool)>) {
    let message = "building the GPU compositor panicked";
    (BuildState::Failed(photocraft_gpu::Unsupported(message.into())), Err((message.into(), false)))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start(device: &eframe::wgpu::Device, format: eframe::wgpu::TextureFormat, ctx: &egui::Context, slot: &Slot, completion: &Completion, progress: &Progress) {
    let mut state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !matches!(*state, BuildState::NotStarted) {
        return;
    }
    *state = BuildState::Building;
    let (device, ctx, out) = (device.clone(), ctx.clone(), slot.clone());
    let (worker_completion, worker_progress) = (completion.clone(), progress.clone());
    let spawned = std::thread::Builder::new().name("gpu-compositor-build".into()).spawn(move || {
        let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
        let progressed = || {
            worker_progress.store(true, std::sync::atomic::Ordering::Release);
            ctx.request_repaint();
        };
        let publish = |state: BuildState| *out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = state;
        let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| photocraft_gpu::Compositor::try_new_warming(&device, format, threads)));
        let outcome = match first {
            Ok(Ok((comp, warmup))) => {
                publish(BuildState::Ready(Box::new(comp)));
                progressed();
                let rest = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| warmup.finish(&device, progressed)));
                match rest {
                    Ok(Ok(())) => Ok(()),
                    // A pipeline the plain ones don't need failed: as when the whole build
                    // failed before, every document goes back to the CPU compositor.
                    Ok(Err(error)) => {
                        let (state, outcome) = failed(error);
                        publish(state);
                        outcome
                    }
                    Err(_) => {
                        let (state, outcome) = panicked();
                        publish(state);
                        outcome
                    }
                }
            }
            Ok(Err(error)) => {
                let (state, outcome) = failed(error);
                publish(state);
                outcome
            }
            Err(_) => {
                let (state, outcome) = panicked();
                publish(state);
                outcome
            }
        };
        *worker_completion.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
        ctx.request_repaint();
    });
    if let Err(error) = spawned {
        record_spawn_failure(&mut state, completion, &error);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn record_spawn_failure(state: &mut BuildState, completion: &Completion, error: &std::io::Error) {
    let message = format!("failed to spawn GPU compositor build thread: {error}");
    *state = BuildState::Failed(photocraft_gpu::Unsupported(message.clone()));
    *completion.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Err((message, false)));
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn spawn_failure_is_reported_as_retryable() {
        let completion = super::Completion::default();
        let mut state = super::BuildState::Building;
        super::record_spawn_failure(&mut state, &completion, &std::io::Error::other("resource exhausted"));
        assert!(matches!(state, super::BuildState::Failed(_)));
        let outcome = completion.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        assert_eq!(outcome, Some(Err(("failed to spawn GPU compositor build thread: resource exhausted".into(), false))));
    }

    #[test]
    fn compositor_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<photocraft_gpu::Compositor>();
    }
}

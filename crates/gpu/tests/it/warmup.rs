//! The app's background build hands the compositor over once the pipelines of plain layers are
//! built (`Compositor::try_new_warming`) and builds the rest afterwards (`Warmup::finish`): on
//! DX12, FXC compiled all of them for about 8 s while every document drew on the CPU. Meanwhile a
//! plain document draws on the GPU, and one that needs a pipeline still missing is refused before
//! the render starts, so the app draws it on the CPU without compiling on its own thread and
//! without dropping the caches a failed render discards. Skips when no GPU adapter exists.

use photocraft_color::{BlendMode, Color, ColorMode, SampleType};
use photocraft_doc::{Document, Effect, Layer, LayerContent};
use photocraft_geom::{Rect, Size};
use photocraft_gpu::{Compositor, PIPELINES_WARMING, render_to_vec, render_to_vec_stats};
use photocraft_raster::Surface;

use crate::GPU_LOCK;

fn device() -> Option<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let instance = crate::instance();
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        eprintln!("skipping: no adapter");
        return None;
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    Some((adapter, device, queue))
}

/// A white document with a red square, with a drop shadow when `shadow`.
fn doc(shadow: bool) -> Document {
    let mut doc = Document::with_background("warmup", Size::new(64, 64), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    let mut s = Surface::new(doc.pixel_format());
    s.fill_rect(Rect::new(16, 16, 40, 40), &[0.9, 0.1, 0.1, 1.0]);
    let mut layer = Layer::new("square", LayerContent::Raster(s));
    if shadow {
        layer.effects.items.push(Effect::default_drop_shadow());
    }
    doc.layers.push(layer);
    doc
}

/// A white document under four half-transparent layers covering it, blending `mode`: a run of
/// plain layers the compositor draws as one batched pass (a run starts only at a layer over the
/// whole chunk).
fn squares(mode: BlendMode) -> Document {
    let mut doc = Document::with_background("batched", Size::new(64, 64), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    for i in 0..4 {
        let mut s = Surface::new(doc.pixel_format());
        s.fill_rect(Rect::new(0, 0, 64, 64), &[0.2 * i as f32, 0.5, 0.9 - 0.2 * i as f32, 0.5]);
        let mut layer = Layer::new(format!("layer {i}"), LayerContent::Raster(s));
        layer.blend = mode;
        doc.layers.push(layer);
    }
    doc
}

#[test]
fn plain_layers_draw_on_the_gpu_while_effect_pipelines_are_still_built() {
    let _lock = GPU_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some((adapter, device, queue)) = device() else { return };
    let (mut comp, warmup) = Compositor::try_new_warming(&device, Compositor::preferred_acc_format(&adapter), 2).expect("the plain layers' pipelines");
    let (handed_over, total) = comp.pipeline_counts();
    assert!(handed_over < total, "handed over before every pipeline is built ({handed_over} of {total})");

    let plain = doc(false);
    let pixels = render_to_vec(&mut comp, &device, &queue, &plain, plain.bounds()).expect("a plain document draws while the rest is built");
    let at = |x: usize, y: usize| pixels[y * 64 + x];
    assert!(at(20, 20)[1] < at(4, 4)[1], "the square is drawn over the white background");
    let resident = comp.resident_bytes();
    assert!(resident > 0);

    // A layer effect needs effect-map pipelines the warm-up hasn't built: refused up front.
    let shadowed = doc(true);
    if comp.supports(&shadowed).is_err() {
        eprintln!("skipping the effect half: this adapter has no effect-map render targets");
        return;
    }
    let refused = render_to_vec(&mut comp, &device, &queue, &shadowed, shadowed.bounds());
    assert!(matches!(&refused, Err(e) if e.0 == PIPELINES_WARMING), "{refused:?}");
    assert_eq!(comp.pipeline_counts().0, handed_over, "a refused render builds nothing on the caller's thread");
    assert_eq!(comp.resident_bytes(), resident, "a refused render keeps the pages it would discard on failure");

    // Runs of Normal layers batch with a kernel built before the hand-over; runs with another
    // blend mode with the general batch kernel, which the warm-up builds last unless asked.
    let normal = squares(BlendMode::Normal);
    let (_, stats) = render_to_vec_stats(&mut comp, &device, &queue, &normal, normal.bounds()).expect("a run of Normal layers draws while the rest is built");
    assert!(stats.normal_batches > 0, "the Normal layers were batched: {stats:?}");
    let multiplied = squares(BlendMode::Multiply);
    let refused = render_to_vec(&mut comp, &device, &queue, &multiplied, multiplied.bounds());
    assert!(matches!(&refused, Err(e) if e.0 == PIPELINES_WARMING), "{refused:?}");

    // The warm-up builds what the refused renders needed before the rest, and is then done.
    let (mut steps, mut shadow_at, mut multiply_at) = (0, None, None);
    warmup
        .finish(&device, || {
            steps += 1;
            if shadow_at.is_none() && comp.pipelines_ready(&shadowed).is_ok() {
                shadow_at = Some(steps);
            }
            if multiply_at.is_none() && comp.pipelines_ready(&multiplied).is_ok() {
                multiply_at = Some(steps);
            }
        })
        .expect("the remaining pipelines");
    assert!(shadow_at.is_some_and(|at| at < steps), "the shadowed document was ready at step {shadow_at:?} of {steps}");
    assert!(multiply_at.is_some_and(|at| at < steps), "the multiplied document was ready at step {multiply_at:?} of {steps}, not with the kernel built last");
    assert_eq!(comp.pipeline_counts().0, total);
    assert!(render_to_vec(&mut comp, &device, &queue, &shadowed, shadowed.bounds()).is_ok(), "drawn once the warm-up is done");
    let (_, stats) = render_to_vec_stats(&mut comp, &device, &queue, &multiplied, multiplied.bounds()).expect("drawn once the warm-up is done");
    assert!(stats.layers_batched > 0 && stats.normal_batches == 0, "the Multiply layers were batched with the general kernel: {stats:?}");
}

//! Free Transform of a layer's unlinked mask by itself: the canvas shows the document with the
//! mask where the box has it now, as Photoshop does, so what the mask reveals follows the box
//! while it moves. The mask's values used to preview in grey over the document with them
//! vacated, and the picture under them only appeared once the transform was committed.
//!
//! A change of the box rebuilds the mask ([`photocraft_engine::transform_cmds::lone_moved`]) and
//! the preview document, under a new canvas key; the canvas redraws only the area the mask left
//! and entered ([`super::damage`]).

use std::sync::Arc;

use photocraft_doc::{Document, LayerId};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use super::{TransformPreview, TransformSession};
use crate::PhotocraftApp;

/// Bits of a canvas key below the serial ([`TransformPreview`]'s key is `preview_key(session)`
/// with the serial above them).
const SERIAL_SHIFT: u32 = 44;
/// Serials wrap below this, keeping the top bit clear.
const SERIALS: u64 = 1 << 19;
/// Pixels a bicubic resample reaches past the box.
const RESAMPLE_REACH: i32 = 3;
/// Widest reach a mask's feather is given (Properties caps Feather at 1000 px).
const MAX_FEATHER_REACH: i32 = 3000;

/// The live mask of an open box: what [`refresh`] needs to rebuild the preview document.
pub(crate) struct LoneLive {
    layer: LayerId,
    /// `{"target": "mask"}`, for [`photocraft_engine::transform_cmds::lone_target_mut`].
    target: Value,
    /// The document as the box opened on it.
    base: Arc<Document>,
    /// The mask with the moving values lifted out, and those values (grey + alpha).
    rest: Surface,
    lifted: Surface,
    rect: [f64; 4],
    /// The box and interpolation the preview document has the mask at.
    shown: ([[f64; 2]; 4], String),
    serial: u64,
    /// How far past a changed mask value the composite changes (the mask's feather).
    reach: i32,
}

impl LoneLive {
    /// The live preview for a Free Transform of `target` on `layer` of `doc`, when the canvas
    /// shows that mask: an enabled mask of a visible layer. `None` otherwise (an alpha channel, the
    /// Quick Mask, a hidden layer or a disabled mask keep the grey preview).
    pub(super) fn new(doc: &Arc<Document>, layer: LayerId, target: &Value, rest: &Surface, lifted: &Surface, rect: [f64; 4], interpolation: &str) -> Option<Self> {
        if target.as_str() != Some("mask") {
            return None;
        }
        let l = doc.layer(layer).filter(|l| l.visible)?;
        let m = l.mask.as_ref().filter(|m| m.enabled && !m.linked)?;
        let feather = if m.feather.is_finite() { (m.feather.max(0.0) * 3.0).ceil().min(MAX_FEATHER_REACH as f32) as i32 } else { MAX_FEATHER_REACH };
        Some(Self {
            layer,
            target: json!({ "target": target }),
            base: doc.clone(),
            rest: rest.clone(),
            lifted: lifted.clone(),
            rect,
            shown: (super::corners(rect), interpolation.to_owned()),
            serial: 0,
            reach: feather.saturating_add(RESAMPLE_REACH),
        })
    }

    /// The document area the box covers at `quad`, with the reach of a change there.
    fn area(&self, quad: &[[f64; 2]; 4]) -> Rect {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for [x, y] in quad {
            (x0, y0, x1, y1) = (x0.min(*x), y0.min(*y), x1.max(*x), y1.max(*y));
        }
        let canvas = self.base.bounds();
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return canvas;
        }
        // `as` saturates: a box far off the canvas clamps to it.
        Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32).inflate(self.reach).intersect(&canvas)
    }
}

/// The canvas key of the preview document an open box shows.
pub(crate) fn shown_key(pv: &TransformPreview) -> u64 {
    let serial = pv.lone.as_ref().map_or(0, |l| l.serial % SERIALS);
    super::preview_key(pv.session) ^ (serial << SERIAL_SHIFT)
}

/// Is canvas key `k` one of the previews of the box whose first key is `key`?
pub(super) fn same_box(k: u64, key: u64) -> bool {
    k >> 63 == 0 && (k ^ key) & ((1 << SERIAL_SHIFT) - 1) == 0
}

/// Bring the preview document of an open box on a lone mask up to the box: rebuilt when the box
/// or its interpolation changed since it was built.
pub(crate) fn refresh(app: &mut PhotocraftApp) {
    let (Some(t), Some(pv)) = (&app.ui.transform, &mut app.transform_preview) else { return };
    if t.session != pv.session || pv.committing.is_some() {
        return;
    }
    let old_key = shown_key(pv);
    let Some(live) = pv.lone.as_mut() else { return };
    let Some((doc, step)) = rebuild(live, t) else { return };
    pv.doc = Arc::new(doc);
    let new_key = shown_key(pv);
    if let Some(o) = app.transform_area.as_mut().filter(|o| o.live && o.key == super::preview_key(pv.session)) {
        o.area = if o.area.is_empty() { step } else if step.is_empty() { o.area } else { o.area.union(&step) };
        o.step = Some((old_key, new_key, step));
    }
}

/// The preview document for the box `t`, and the area it changed since the last one; `None` when
/// nothing changed or the mask can't be moved there (the last preview stays).
fn rebuild(live: &mut LoneLive, t: &TransformSession) -> Option<(Document, Rect)> {
    let want = (t.quad, t.interpolation.clone());
    if live.shown == want {
        return None;
    }
    let before = live.area(&live.shown.0);
    let canvas = live.base.bounds();
    let clip = canvas.inflate(live.reach);
    // Shown either way: a collapsed or oversized box isn't tried again each frame.
    live.shown = want;
    let moved = match photocraft_engine::transform_cmds::lone_moved(&live.rest, &live.lifted, live.rect, t.quad, &t.interpolation, clip) {
        Ok(s) => s,
        Err(e) => {
            log::debug!("Free Transform mask preview: {e}");
            return None;
        }
    };
    let mut doc = (*live.base).clone();
    let slot = photocraft_engine::transform_cmds::lone_target_mut(&mut doc, Some(live.layer), &live.target).ok().flatten()?;
    *slot = moved;
    live.serial = live.serial.wrapping_add(1);
    let after = live.area(&t.quad);
    let step = match (before.is_empty(), after.is_empty()) {
        (true, _) => after,
        (_, true) => before,
        _ => before.union(&after),
    };
    Some((doc, step))
}

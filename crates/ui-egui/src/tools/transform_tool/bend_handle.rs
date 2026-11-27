//! The bend handle of a preset warp (Arc, Flag, Bulge…): one square on the warped box that bends
//! the whole picture. Dragging it sets the style's Bend, as the options bar's Bend field does, and
//! the warp stays that style with its H and V, so a smart object or type layer keeps it as a
//! style. A press anywhere else on a preset still turns it into a custom mesh (warp.rs).
//!
//! The handle sits on a point of the box that the style moves: the middle of the top edge for
//! the arcs, the bottom edge for Arc Lower and Shell Lower, a quarter along the top edge for Flag
//! and Fish, a point inside the box for Wave, Fisheye and Twist (the axes swapped when the warp
//! is vertical). It follows the pointer as closely as the style lets it: the drag picks the bend
//! that brings it nearest.

use super::{Color32, CursorIcon, Pos2, Stroke, ToolEvent, TransformPreview, ViewXform, Warp, WarpDrag, vec2};

/// The points of the box the handle may sit on, as `(u, v)` across it for a horizontal warp, in
/// the order tried. The first that the style moves is used, so the handle always moves with the
/// bend.
const SPOTS: [(f64, f64); 6] = [(0.5, 0.0), (0.5, 1.0), (0.25, 0.0), (0.25, 0.5), (0.5, 0.25), (0.25, 0.25)];

/// A spot counts as moved when a bend of 50 takes it this share of the box's shorter side away.
const MOVES: f64 = 0.05;

/// The bend range the handle drags through, as the Bend field takes it.
const LIMIT: f64 = 100.0;

/// The source point (in the box, document px) the handle of preset warp `w` stands for.
fn spot(w: &Warp) -> [f64; 2] {
    let b = w.bounds;
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    let at = |(u, v): (f64, f64)| {
        let (u, v) = if w.vertical { (v, u) } else { (u, v) };
        [b[0] + u * bw, b[1] + v * bh]
    };
    // Chosen by the style and its orientation only, so the handle doesn't jump as H, V or the
    // bend change.
    let probe = Warp { bend: 50.0, h_distort: 0.0, v_distort: 0.0, ..w.clone() };
    let reach = MOVES * bw.abs().min(bh.abs());
    SPOTS
        .into_iter()
        .map(at)
        .find(|p| {
            let (x, y) = probe.map(p[0], p[1]);
            (x - p[0]).hypot(y - p[1]) > reach
        })
        .unwrap_or_else(|| at(SPOTS[0]))
}

/// Where the handle of `w` is (document px): on its warped box, when `w` is one of the presets.
pub(super) fn bend_handle(w: &Warp) -> Option<[f64; 2]> {
    if !w.style.is_preset() {
        return None;
    }
    let p = spot(w);
    let (x, y) = w.map(p[0], p[1]);
    Some([x, y])
}

/// Whether document point `p` is within `tol` of the handle of `w`.
pub(super) fn bend_hit(w: &Warp, p: [f64; 2], tol: f64) -> bool {
    bend_handle(w).is_some_and(|h| (h[0] - p[0]).hypot(h[1] - p[1]) < tol)
}

/// The bend that brings the handle of `w` nearest `target`, within ±100 (or the reach of a
/// stored bend past that, from a file), to a tenth as the Bend field shows it. Ties keep the
/// bend nearest `bend0`, the bend at the press, so a press that doesn't move changes nothing.
pub(super) fn bend_toward(w: &Warp, target: [f64; 2], bend0: f64) -> f64 {
    let limit = LIMIT.max(bend0.abs());
    let src = spot(w);
    let off = |b: f64| {
        let (x, y) = Warp { bend: b, ..w.clone() }.map(src[0], src[1]);
        (x - target[0]).hypot(y - target[1])
    };
    // `(bend, offset)`: a bend replaces the best so far only when it is clearly nearer.
    let nearer = |best: (f64, f64), b: f64| {
        let d = off(b);
        if d < best.1 - 1e-6 { (b, d) } else { best }
    };
    // Every whole percent, then the tenths round the nearest one.
    let whole = (0..=(2.0 * limit).ceil() as i64).map(|k| (-limit + k as f64).min(limit)).fold((bend0, off(bend0)), nearer);
    let tenth = (whole.0 * 10.0).round() / 10.0;
    (-10..=10).map(|k| (tenth + f64::from(k) / 10.0).clamp(-limit, limit)).fold(whole, nearer).0
}

/// Pointer input on the bend handle of a preset warp. A press on the handle grabs it (and returns
/// true); moving sets the bend ([`bend_toward`]) so the handle follows. Returns false when the
/// event is not the handle's, for the grid's own drags.
pub(super) fn bend_pointer(w: &mut Warp, pv: &mut TransformPreview, ev: ToolEvent, tol: f64) -> bool {
    match ev {
        ToolEvent::Down { x, y, .. } => {
            let Some(at0) = bend_handle(w).filter(|_| bend_hit(w, [x, y], tol)) else { return false };
            pv.warp_drag = Some(WarpDrag::Bend { start: [x, y], at0, bend0: w.bend });
            true
        }
        ToolEvent::Move { x, y, .. } | ToolEvent::Up { x, y } => {
            let Some(WarpDrag::Bend { start, at0, bend0 }) = pv.warp_drag else { return false };
            w.bend = bend_toward(w, [at0[0] + x - start[0], at0[1] + y - start[1]], bend0);
            if matches!(ev, ToolEvent::Up { .. }) {
                pv.warp_drag = None;
            }
            true
        }
    }
}

/// The cursor over the handle of `w`: a resize arrow along the way the handle moves (as the view
/// turns it), or `None` off the handle.
pub(super) fn bend_cursor(w: &Warp, p: [f64; 2], tol: f64, xf: &ViewXform) -> Option<CursorIcon> {
    if !bend_hit(w, p, tol) {
        return None;
    }
    let src = spot(w);
    let at = |b: f64| Warp { bend: b, ..w.clone() }.map(src[0], src[1]);
    let (a, b) = (at(w.bend - 1.0), at(w.bend + 1.0));
    let dir = [b.0 - a.0, b.1 - a.1];
    Some(if dir[0].hypot(dir[1]) > 1e-9 { crate::tool_cursor::resize(dir, xf) } else { CursorIcon::Crosshair })
}

/// The handle as a white square outlined in the grid's colour, filled with that colour while it
/// is dragged.
pub(super) fn draw_bend_handle(painter: &egui::Painter, w: &Warp, scr: impl Fn([f64; 2]) -> Pos2, pv: &TransformPreview, line: Stroke) {
    let Some(h) = bend_handle(w) else { return };
    let fill = if matches!(pv.warp_drag, Some(WarpDrag::Bend { .. })) { line.color } else { Color32::WHITE };
    let r = egui::Rect::from_center_size(scr(h), vec2(7.0, 7.0));
    painter.rect_filled(r, 0.0, fill);
    painter.rect_stroke(r, 0.0, line, egui::StrokeKind::Inside);
}

#[cfg(test)]
#[path = "warp_bend_handle_tests.rs"]
mod warp_bend_handle_tests;

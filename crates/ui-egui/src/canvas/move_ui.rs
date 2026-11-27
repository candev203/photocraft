//! Move tool drags shown live (#128): while the pointer drags, the canvas shows the document with
//! the moving layers already at the pointer, exactly as `layer.translate` will leave them, and
//! recomposites only where they were and where they are. Releasing commits one `layer.translate`
//! (one history step) whose damage rect refreshes the same area.
//!
//! With a selection, the Move tool drags the selected pixels instead (#578): they float
//! (`select.float`, the canvas shows the piece at the pointer) until ↩, Deselect or any other
//! command drops them, as one "Move" history step.
//!
//! A heavy document (many layers, or large moving layers) drags *lifted* instead (#8925, #8412):
//! as Free Transform previews, the canvas composites the document without the moving layers (and
//! without the layers covering them) once, and the moving layers and the covering ones are drawn
//! over it as textures at the drag's offset. A frame then costs a few textured quads, not a
//! composite of every layer. A layer clipped with layers that stay (a mockup's design) is
//! composited again at each offset with them, its styles and the still layers baked once, on a
//! worker thread, so the drag keeps up with the pointer while the frame catches up. The release
//! commits the same `layer.translate`, and the canvas composites the result exactly.
//!
//! The document under a lifted drag differs from the document only where the layers it hides are
//! ([`Lifted::hole`]): the canvas redraws that area at the press and, at the release, that area and
//! what the move changed, not the whole document. Where that redraw is slow (a background CPU
//! redraw, viewport pages still rendering), the canvas still shows the moving layers in place for
//! a while: drawn at the pointer over it they would leave a copy behind, so they stay in place
//! until it has caught up, and after the release they are drawn where they landed until the
//! canvas shows them there ([`Released`]).

use std::sync::Arc;

use photocraft_doc::{DocId, Document, LayerId};
use photocraft_geom::Rect;
use serde_json::json;

use crate::PhotocraftApp;
use crate::state::Tool;

/// Does the Move tool drag (and do the arrow keys nudge) the selected pixels of the active layer
/// rather than the whole layer, with `tool` in effect? With a selection, as in Photoshop; a layer
/// whose pixels can't float (type, shape, Smart Object, group, position-locked), a hidden layer or
/// several selected layers still move whole, as without one. The canvas cursor asks before the
/// press, and a pointer event passes `canvas::event_tool`, which also sees a ⌘ sent with the event
/// (#2768).
pub(crate) fn moves_selected_pixels_with(app: &PhotocraftApp, tool: Tool) -> bool {
    let Some(st) = app.session.active() else { return false };
    tool == Tool::Move
        && app.ui.transform.is_none()
        && st.doc.selection.is_some()
        && st.selected_layers().len() <= 1
        && st.active_layer.and_then(|id| st.doc.layer(id)).is_some_and(|l| l.visible)
        && app.session.is_enabled("select.float")
}

/// Floats the selected pixels and moves them by (dx, dy) (`select.float`): cuts them the first
/// time, or with `copy` (⌥) floats a duplicate and leaves them; `copy` on a piece already floating
/// drops it where it is and floats a copy of it. False when it failed (reported in the status bar).
pub(crate) fn float_selected(app: &mut PhotocraftApp, copy: bool, dx: f64, dy: f64) -> bool {
    float_selected_as(app, copy, dx, dy, None)
}

/// The start of a Move-tool drag of the selected pixels. An ⌥-drag copy is one "Duplicate" step,
/// as in Photoshop (#11383); a plain drag is "Move".
pub(crate) fn float_selected_for_drag(app: &mut PhotocraftApp, copy: bool) -> bool {
    float_selected_as(app, copy, 0.0, 0.0, copy.then(|| tl!("Duplicate")))
}

fn float_selected_as(app: &mut PhotocraftApp, copy: bool, dx: f64, dy: f64, step_name: Option<&str>) -> bool {
    let floating = app.session.active().is_some_and(|st| photocraft_engine::float_cmds::floating(st).is_some());
    let dropped = if copy && floating { app.run("select.drop", json!({})) } else { Ok(json!(null)) };
    match dropped.and_then(|_| app.run("select.float", json!({"dx": dx, "dy": dy, "copy": copy, "stepName": step_name}))) {
        Ok(_) => {
            crate::snap_ui::follow_cut(app);
            true
        }
        Err(e) => {
            app.ui.status = e;
            app.ui.status_error = true;
            false
        }
    }
}

/// Most pixel memory the layers of a live Move drag may hold. Every frame of the drag shifts
/// copies of them by a pixel offset that is rarely a whole tile, so a multi-gigabyte layer would
/// copy gigabytes per pointer event on the UI thread and could run the machine out of memory
/// (#6114, #6163). Past it the drag shows the outline alone, as with Preferences › Interface ›
/// Show bounding box when dragging layer, and the release moves the layers once.
const LIVE_LIMIT: u64 = 512 << 20;

/// Pixel memory a shift of `s` by a pixel offset that isn't a whole tile writes, as
/// `Surface::translated` builds it: each target tile reads a 2 × 2 block of source tiles (one for
/// every block holding a stored tile, so isolated tiles each straddle four), and a block inside the
/// content whose four tiles are all stored is built once per distinct set of tiles. The inside of
/// a solid fill (one shared tile, `fill_rect`, PSD import) therefore costs one tile however large
/// it is; only its edge is written. Counts tile identities, never pixels: cheap at drag start.
fn shift_bytes(s: &photocraft_raster::Surface) -> u64 {
    let b = photocraft_compose::bounds::content_bounds(s);
    if b.is_empty() {
        return 0;
    }
    let stored: std::collections::HashMap<(i32, i32), usize> =
        s.tiles().filter(|(c, _)| !c.rect().intersect(&b).is_empty()).map(|(c, t)| ((c.tx, c.ty), Arc::as_ptr(t) as usize)).collect();
    let blocks: std::collections::HashSet<(i32, i32)> =
        stored.keys().flat_map(|&(x, y)| [(x.saturating_sub(1), y.saturating_sub(1)), (x, y.saturating_sub(1)), (x.saturating_sub(1), y), (x, y)]).collect();
    let mut built = std::collections::HashSet::new();
    let mut written = 0u64;
    for (x, y) in blocks {
        let (x1, y1) = (x.saturating_add(1), y.saturating_add(1));
        let corners = [(x, y), (x1, y), (x, y1), (x1, y1)].map(|c| stored.get(&c).copied());
        let inside = b.contains_rect(&photocraft_geom::TileCoord::new(x, y).rect().union(&photocraft_geom::TileCoord::new(x1, y1).rect()));
        let shared = match corners {
            [Some(p0), Some(p1), Some(p2), Some(p3)] if inside => !built.insert([p0, p1, p2, p3]),
            _ => false,
        };
        if !shared {
            written += 1;
        }
    }
    // Blocks are not trimmed to the moved content; the targets `translated` builds are, so they
    // never exceed the tiles the content can reach either.
    let t = photocraft_geom::TILE_SIZE as u64;
    let reach = (u64::from(b.width()).div_ceil(t) + 1).saturating_mul(u64::from(b.height()).div_ceil(t) + 1);
    written.min(reach).saturating_mul(t * t).saturating_mul(s.format().bytes_per_pixel() as u64)
}

/// Whether the pixel memory a live drag frame writes for the move targets `ids` of `doc` exceeds
/// `limit`, counting what `moved_target` shifts: a target whose unlinked mask is dragged alone
/// (`mask_target`) copies that mask only and its descendants stay put; any other target shifts its
/// content and linked mask (and a smart object's filter mask), and every layer inside it likewise (a group's contents move whole).
fn exceeds(doc: &Document, ids: &[LayerId], limit: u64, mask_target: bool) -> bool {
    let mut total = 0u64;
    for id in ids {
        let Some(root) = doc.layer(*id) else { continue };
        let moving = if mask_target && photocraft_engine::layer_multi_cmds::moves_mask_alone(root) {
            total = total.saturating_add(root.mask.as_ref().map_or(0, |m| shift_bytes(&m.surface)));
            Vec::new()
        } else {
            with_descendants(doc, &[*id])
        };
        for l in moving.iter().filter_map(|d| doc.layer(*d)) {
            let content = l.surface().map_or(0, shift_bytes);
            let mask = l.mask.as_ref().filter(|m| m.linked).map_or(0, |m| shift_bytes(&m.surface));
            // `shift_smart` shifts a smart object's filter mask too, linked or not.
            let filter_mask = match &l.content {
                photocraft_doc::LayerContent::Smart(sm) => sm.filter_mask.as_ref().map_or(0, |m| shift_bytes(&m.surface)),
                _ => 0,
            };
            total = total.saturating_add(content).saturating_add(mask).saturating_add(filter_mask);
        }
        if total > limit {
            return true;
        }
    }
    false
}

/// Preview keys of move drags: `BASE + n`, one per offset shown (see `canvas::display_doc`).
/// [`PATTERN_BIT`] marks a wrapped preview so a mid-drag Pattern Preview toggle cannot reuse
/// the other mode's cached pixels (`is_preview_key` still holds: `BASE + bit + n < BASE << 1`).
const BASE: u64 = 1 << 39;
const PATTERN_BIT: u64 = 1 << 20;

/// The display key of a lifted drag: one for every offset, since the document under the moving
/// layers doesn't change while it lasts.
const LIFTED: u64 = BASE + (1 << 38);

/// Documents with at least this many visible layers drag lifted.
const LIFT_LAYERS: usize = 40;

/// Moving layers reaching over at least this many pixels drag lifted.
const LIFT_PX: u64 = 8_000_000;

/// A lifted drag: the document under the moving layers, and what is drawn over it.
pub(crate) struct Lifted {
    /// The live document the drag started from.
    doc: Arc<Document>,
    /// The layers over the topmost moving one, drawn over the moving ones ([`layers_above`]).
    above: Vec<LayerId>,
    /// The layers drawn over the document under the drag: the moving ones and the clipping groups
    /// they are part of ([`clip_units`]).
    unit: Vec<LayerId>,
    /// The layers a live frame shifts: the moving ones, or the groups that move whole ([`rigid`]).
    frame_ids: Vec<LayerId>,
    /// `unit` alone, as composited into `rect` (document pixels at offset (0, 0)).
    solo: Arc<Document>,
    rect: Rect,
    /// Where the moving layers reach at offset (0, 0).
    reach: Rect,
    /// Part of `unit` stays put (a design clipped to a mockup's base moves, the base doesn't):
    /// `solo` is composited again at each offset (`frame`) rather than drawn shifted.
    live: bool,
    /// The textures of `solo` (unless `live`) and of the covering layers, made on the first draw
    /// (they need the context).
    textures: Option<(Option<crate::transform_tex::PreviewTextures>, crate::transform_tool::Above)>,
    /// The latest `live` frame: its offset, the area it covers and its texture.
    frame: Option<((i32, i32), Rect, crate::transform_tex::PreviewTextures)>,
    /// The `live` frame being composited off the UI thread, which a heavy unit takes tens of
    /// milliseconds over: the canvas keeps drawing the latest one meanwhile.
    running: Option<std::sync::mpsc::Receiver<Option<LiveImage>>>,
    /// Where the document under the drag differs from the document, on the canvas: where the
    /// layers it hides (`unit` and `above`) are. `None` when that isn't bounded (an adjustment
    /// among them reaches everything under it).
    hole: Option<Rect>,
    /// The canvas has shown the document under the drag over `hole` (nothing there was still being
    /// redrawn): from then on the moving layers are drawn at the pointer. Before, they are drawn
    /// where they are, since the canvas may still show them there.
    ready: bool,
}

/// A lifted drag that was released: its layers drawn where the release moved them, over the
/// canvas, until the canvas shows the moved document over `area` (the frame after the release at
/// the earliest: the canvas drew the release's frame before the release).
pub(crate) struct Released {
    doc: DocId,
    /// The revision the drag showed, and the one its `layer.translate` made.
    revision: u64,
    committed: u64,
    offset: (i32, i32),
    /// Where the canvas changes from the document under the drag to the moved document: the
    /// drag's `hole` and what the move changed. `None`: anywhere.
    area: Option<Rect>,
    lifted: Lifted,
    /// The pass it was first drawn in (`egui::Context::cumulative_pass_nr`).
    pass: Option<u64>,
}

impl Released {
    /// The document it was dragged in.
    pub(crate) fn doc(&self) -> DocId {
        self.doc
    }
}

/// A `live` frame's offset, the area it covers, its texels and their uv extent.
type LiveImage = ((i32, i32), Rect, egui::ColorImage, [f32; 2]);

pub(crate) struct MovePreview {
    doc: DocId,
    revision: u64,
    /// Layers that move ([`photocraft_engine::layer_multi_cmds::move_targets`]).
    ids: Vec<LayerId>,
    /// `ids` and every layer inside them: the layers shown at the drag's offset.
    moving: Vec<LayerId>,
    /// What moving them can change at offset (0, 0), not clipped to the canvas: a layer larger
    /// than the canvas brings its pixels from beyond the edge into view (`None` = anything).
    bounds: Option<Rect>,
    canvas: Rect,
    /// Offsets shown so far, by preview key (`BASE + index`, with [`PATTERN_BIT`] when wrapping).
    offsets: Vec<(i32, i32)>,
    /// The document at the latest offset.
    shown: Option<Arc<Document>>,
    /// Shows a floating selection (`select.float`): offsets are the piece's, from where it was cut.
    floating: bool,
    /// The drag is lifted ([`Lifted`]): `shown` is the document under the moving layers.
    lifted: Option<Lifted>,
    /// The moving layers hold more pixels than [`LIVE_LIMIT`]: they aren't copied for every frame
    /// of the drag, which shows its outline alone (#6114, #6163).
    too_big: bool,
    /// View › Pattern Preview: pixels wrap, so a partial damage rect would leave the far edge stale.
    pattern: bool,
}

impl MovePreview {
    fn key(&self) -> u64 {
        if self.lifted.is_some() {
            return LIFTED;
        }
        BASE + self.offsets.len() as u64 + if self.pattern { PATTERN_BIT } else { 0 }
    }
    fn offset_of(&self, key: u64) -> Option<(i32, i32)> {
        if key == 0 {
            return Some((0, 0));
        }
        if (key & PATTERN_BIT != 0) != self.pattern {
            return None;
        }
        let i = usize::try_from((key & !PATTERN_BIT).checked_sub(BASE + 1)?).ok()?;
        self.offsets.get(i).copied()
    }
    fn area(&self, d: (i32, i32)) -> Option<Rect> {
        if self.pattern {
            return Some(self.canvas);
        }
        let b = self.bounds?;
        Some(if b.is_empty() { b } else { b.translate(d.0, d.1).inflate(1).intersect(&self.canvas) })
    }
}

/// `layer.translate` params, plus `"wrap": true` while View › Pattern Preview is on.
pub(crate) fn pattern_wrap(app: &PhotocraftApp, mut args: serde_json::Value) -> serde_json::Value {
    if app.ui.view.pattern_preview
        && let Some(obj) = args.as_object_mut()
    {
        obj.insert("wrap".into(), json!(true));
    }
    args
}

/// The whole-pixel offset of the current Move drag on document `idx`, if one is under way.
fn drag_offset(app: &PhotocraftApp) -> Option<(i32, i32)> {
    let d = app.drag.as_ref().filter(|d| d.tool == Tool::Move)?;
    let end = d.points.last().map_or(d.start, |p| [p[0], p[1]]);
    let dx = (end[0] - d.start[0]).round().clamp(-1e7, 1e7) as i32;
    let dy = (end[1] - d.start[1]).round().clamp(-1e7, 1e7) as i32;
    Some((dx, dy))
}

/// The ΔX/ΔY values shown beside the pointer while the Move tool drags layers or selected pixels,
/// as in Photoshop (#5727): the whole pixels the release will move them. Free Transform shows its
/// own (`transform_tool::live_readout`). `None` until the pointer moves.
pub(crate) fn offset_readout(app: &PhotocraftApp) -> Option<[String; 2]> {
    app.drag.as_ref().filter(|d| d.points.len() > 1)?;
    let (dx, dy) = drag_offset(app)?;
    Some([dx, dy].map(|v| format!("{v} px")))
}

/// The document to show while a Move drag is under way on document `idx`: the moving layers at
/// the pointer. `None` without a drag (or when the layers can't move: locked, say; the drag then
/// shows its ΔX/ΔY readout and the release reports why).
pub(crate) fn display_doc(app: &mut PhotocraftApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    if app.session.active_index() == Some(idx)
        && let Some(st) = app.session.documents().get(idx)
        && photocraft_engine::float_cmds::floating(st).is_some()
    {
        return floating_doc(app, idx);
    }
    // Preferences › Interface › Show bounding box when dragging layer: the outline only.
    if app.session.active_index() != Some(idx) || app.session.prefs().interface.show_bounding_box_when_dragging_layer {
        return None;
    }
    let Some(offset) = drag_offset(app) else {
        app.move_preview = None;
        return None;
    };
    let mask_target = app.layer_mask_targeted();
    let st = app.session.documents().get(idx)?;
    let (doc_id, revision, doc) = (st.doc.id, st.revision, st.doc.clone());
    let pattern = app.ui.view.pattern_preview;
    // A toggle of Pattern Preview mid-drag drops the old keys; `damage` is then `None` and the
    // canvas recomposites, so preview pixels and the release share the live mode.
    if app.move_preview.as_ref().is_some_and(|p| p.doc == doc_id && p.revision == revision && p.pattern != pattern) {
        app.move_preview = None;
    }
    let fresh = app.move_preview.as_ref().is_some_and(|p| p.doc == doc_id && p.revision == revision);
    if !fresh {
        let ids = photocraft_engine::layer_multi_cmds::move_targets(&doc, st.selected_layers());
        if ids.is_empty() {
            return None;
        }
        let all = Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
        // The context-free bound: it moves with the layer. `change_bounds_in` is an in-place bound
        // (the layers beneath an adjustment, or a clip base, stay put), so it can't be translated.
        let bounds = ids.iter().try_fold(Rect::EMPTY, |acc, id| Some(acc.union(&photocraft_compose::change_bounds(doc.layer(*id)?, all)?)));
        let canvas = doc.bounds();
        let moving = with_descendants(&doc, &ids);
        let too_big = exceeds(&doc, &ids, LIVE_LIMIT, mask_target);
        let bounds = bounds.map(|b| moving.iter().filter_map(|id| shape_reach(doc.layer(*id)?, canvas)).fold(b, |acc, r| acc.union(&r)));
        // Moving them changes nothing on the canvas: nothing to composite again.
        let bounds = if moving.iter().all(|id| doc.layer(*id).is_some_and(still)) { Some(Rect::EMPTY) } else { bounds };
        // Layers over the live limit show their outline alone; they aren't lifted either.
        let lifted = bounds.filter(|b| !too_big && !pattern && lifts(&doc, &ids, *b, mask_target)).and_then(|b| lift(&doc, &ids, b));
        // A new drag: an earlier one's released layers are no longer drawn over the canvas.
        app.move_release = None;
        app.move_preview = Some(MovePreview {
            doc: doc_id,
            revision,
            ids,
            moving,
            bounds,
            canvas,
            offsets: Vec::new(),
            shown: None,
            floating: false,
            lifted,
            too_big,
            pattern,
        });
    }
    let p = app.move_preview.as_mut()?;
    if p.too_big {
        return None;
    }
    if offset == (0, 0) && p.offsets.is_empty() {
        return None;
    }
    if let Some(l) = &p.lifted {
        // The document under the moving layers stays; only where they are drawn changes.
        if p.shown.is_none() {
            let base = (*l.doc).clone();
            let mut base = hide_lifted(base, &l.unit, &l.above);
            base = photocraft_engine::mode_cmds::display_document(&base).unwrap_or(base);
            p.shown = Some(Arc::new(base));
        }
        if p.offsets.last() != Some(&offset) {
            p.offsets.push(offset);
        }
        return Some((p.shown.clone()?, p.key()));
    }
    if p.offsets.last() != Some(&offset) {
        let t0 = crate::gpu_canvas::now_ms();
        let wrap = app.ui.view.pattern_preview.then_some(doc.bounds());
        match photocraft_engine::layer_multi_cmds::moved_wrapping(&doc, &p.ids, offset.0, offset.1, mask_target, wrap) {
            Ok(d) => {
                // Duotone documents display through their inks.
                let d = photocraft_engine::mode_cmds::display_document(&d).unwrap_or(d);
                p.shown = Some(Arc::new(d));
                p.offsets.push(offset);
            }
            Err(_) => {
                p.shown = None;
                return None;
            }
        }
        app.perf.span("move preview", crate::gpu_canvas::now_ms() - t0);
    }
    let p = app.move_preview.as_ref()?;
    Some((p.shown.clone()?, p.key()))
}

/// Does a drag of `ids` (reaching over `bounds` at offset (0, 0)) in `doc` go lifted? On a heavy
/// document: one with [`LIFT_LAYERS`] visible layers, or moving layers over [`LIFT_PX`] pixels.
/// Not when a mask moves alone (it changes how its layer composites, not where).
fn lifts(doc: &Document, ids: &[LayerId], bounds: Rect, mask_target: bool) -> bool {
    fn shown(layers: &[photocraft_doc::Layer]) -> usize {
        layers.iter().filter(|l| l.visible).map(|l| 1 + l.children().map_or(0, shown)).sum()
    }
    let alone = mask_target && ids.iter().filter_map(|id| doc.layer(*id)).any(photocraft_engine::layer_multi_cmds::moves_mask_alone);
    let px = u64::from(bounds.width()) * u64::from(bounds.height());
    !alone && !bounds.is_empty() && (shown(&doc.layers) >= LIFT_LAYERS || px >= LIFT_PX)
}

/// The clipping groups (base and clipped layers) the moving layers `ids` take part in, into `out`:
/// one of `ids` clipped or a base, or a group so placed that holds one of them. Their members
/// composite through the base where it is *now*, so a lifted drag draws them together (#8925): a
/// mockup's design clipped to the mug stays inside it. Inside a moving group the clipping moves
/// with it, so its contents aren't searched.
fn clip_units(layers: &[photocraft_doc::Layer], ids: &[LayerId], out: &mut Vec<LayerId>) {
    for (i, l) in layers.iter().enumerate() {
        let moving = ids.contains(&l.id);
        let holds = !moving && l.children().is_some_and(|c| c.iter().any(|c| holds_any(c, ids)));
        if !moving && !holds {
            continue;
        }
        if l.clipped || layers.get(i + 1).is_some_and(|next| next.clipped) {
            let mut start = i;
            while start > 0 && layers.get(start).is_some_and(|l| l.clipped) {
                start -= 1;
            }
            let mut end = i + 1;
            while layers.get(end).is_some_and(|l| l.clipped) {
                end += 1;
            }
            out.extend(layers.get(start..end).unwrap_or_default().iter().map(|l| l.id).filter(|id| !out.contains(id)).collect::<Vec<_>>());
        } else if holds && let Some(c) = l.children() {
            clip_units(c, ids, out);
        }
    }
}

/// Is `l`, or a layer inside it, one of `ids`?
fn holds_any(l: &photocraft_doc::Layer, ids: &[LayerId]) -> bool {
    ids.contains(&l.id) || l.children().is_some_and(|c| c.iter().any(|c| holds_any(c, ids)))
}

/// Hide every layer of `layers` but the `unit` layers and the groups holding them, as
/// [`crate::transform_tool::solo_layers`] does, but keep clipping within `unit`: its bases are
/// part of it.
fn solo_unit(layers: &mut [photocraft_doc::Layer], unit: &[LayerId]) {
    for l in layers {
        if unit.contains(&l.id) {
            continue;
        }
        let holds = l.children().is_some_and(|c| c.iter().any(|c| holds_any(c, unit)));
        match &mut l.content {
            photocraft_doc::LayerContent::Group(g) if holds => {
                l.clipped = false;
                if let Some(board) = &mut g.artboard {
                    board.background = photocraft_doc::ArtboardBackground::Transparent;
                }
                solo_unit(&mut g.children, unit);
            }
            _ => l.visible = false,
        }
    }
}

/// Does a drag leave layer `l` looking as it was? A fill or adjustment layer covers the canvas
/// wherever it is; only a linked mask or a style shows that it moved.
fn still(l: &photocraft_doc::Layer) -> bool {
    matches!(l.content, photocraft_doc::LayerContent::Fill(_) | photocraft_doc::LayerContent::Adjustment(_))
        && l.mask.as_ref().is_none_or(|m| !m.linked)
        && l.vector_mask.as_ref().is_none_or(|v| !v.linked)
        && !photocraft_compose::effects::has_effects(l)
}

/// The lifted drag of `ids` over `bounds` (not cut at the canvas: a drag brings the rest into
/// view). `None` when there is nothing to draw.
fn lift(doc: &Arc<Document>, ids: &[LayerId], bounds: Rect) -> Option<Lifted> {
    // Pixels far beyond the canvas never come into view; a canvas' width or height around it is
    // as far as a drag usually brings them.
    let canvas = doc.bounds();
    let reach = i32::try_from(canvas.width().max(canvas.height())).unwrap_or(i32::MAX / 4);
    let near = canvas.inflate(reach);
    let moving_reach = bounds.intersect(&near);
    if moving_reach.is_empty() {
        return None;
    }
    let mut unit = ids.to_vec();
    clip_units(&doc.layers, ids, &mut unit);
    let moving = with_descendants(doc, ids);
    let live = unit.iter().any(|id| !moving.contains(id));
    // A live frame covers what isn't clipped, as clipped layers show only through their base: the
    // bases that stay (`rect`), and the moving layers' at the offset (`reach`).
    let (rect, moving_reach) = if live {
        let all = Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
        let mut bases = unit.iter().filter(|id| !moving.contains(id)).filter_map(|id| doc.layer(*id)).filter(|l| !l.clipped);
        let still = bases.try_fold(Rect::EMPTY, |acc, l| Some(acc.union(&photocraft_compose::change_bounds(l, all)?))).map_or(near, |r| r.intersect(&near));
        let clipped = ids.iter().all(|id| doc.layer(*id).is_some_and(|l| l.clipped));
        (still, if clipped { Rect::EMPTY } else { moving_reach })
    } else {
        (moving_reach, moving_reach)
    };
    let walk = doc.walk();
    let top = walk.iter().rev().find(|(_, _, l)| unit.contains(&l.id)).map(|(_, _, l)| l.id)?;
    let mut above = Vec::new();
    layers_above(&doc.layers, top, &mut above);
    // Hiding a layer changes the composite only where it can draw (its effects included), wherever
    // it sits in the stack.
    let all = Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
    let hole = unit
        .iter()
        .chain(&above)
        .try_fold(Rect::EMPTY, |acc, id| Some(acc.union(&photocraft_compose::change_bounds(doc.layer(*id)?, all)?)))
        .map(|r| if r.is_empty() { r } else { r.inflate(1).intersect(&canvas) });
    let mut solo = (**doc).clone();
    solo_unit(&mut solo.layers, &unit);
    let frame_ids = if live { rigid(doc, ids) } else { ids.to_vec() };
    if live {
        // What moves whole moves as one pixel layer; what stays bakes as far as it can.
        for id in frame_ids.iter().chain(unit.iter().filter(|id| !moving.contains(id))) {
            let Some(l) = solo.layer_mut(*id) else { continue };
            if frame_ids.contains(id) || !holds_any(l, &frame_ids) {
                if let Some(baked) = bake(doc, l, near) {
                    *l = baked;
                }
            } else if let photocraft_doc::LayerContent::Group(g) = &mut l.content {
                bake_inside(doc, &mut g.children, &frame_ids, near, 0);
            }
        }
    }
    let solo = photocraft_engine::mode_cmds::display_document(&solo).unwrap_or(solo);
    Some(Lifted {
        doc: doc.clone(),
        above,
        unit,
        frame_ids,
        solo: Arc::new(solo),
        rect,
        reach: moving_reach,
        live,
        textures: None,
        frame: None,
        running: None,
        hole,
        ready: false,
    })
}

/// `ids` with each group in which every visible layer moves standing for them (the outermost
/// one): such a group moves as one, its style with it, so a live frame shifts it baked instead of
/// compositing it again (a mockup's design is often a styled group holding one layer). Not a
/// group whose pixel layer would composite differently: a mask that stays put, blending that
/// depends on what is under it, or a Pass Through group whose layers blend with what is under it.
fn rigid(doc: &Document, ids: &[LayerId]) -> Vec<LayerId> {
    use photocraft_doc::{BlendMode, Layer, LayerContent};
    const MAX_DEPTH: usize = 64;
    fn plain(l: &Layer, depth: usize) -> bool {
        !l.visible
            || (depth < MAX_DEPTH
                && l.blend == BlendMode::Normal
                && !matches!(l.content, LayerContent::Adjustment(_))
                && l.children().is_none_or(|c| c.iter().all(|c| plain(c, depth + 1))))
    }
    fn moves(l: &Layer, ids: &[LayerId], depth: usize) -> bool {
        if ids.contains(&l.id) {
            return true;
        }
        let LayerContent::Group(g) = &l.content else { return false };
        depth < MAX_DEPTH
            && g.artboard.is_none()
            && l.mask.as_ref().is_none_or(|m| m.linked)
            && l.vector_mask.as_ref().is_none_or(|v| v.linked)
            && l.advanced.is_default()
            && l.blend_if.is_default()
            && (l.blend != BlendMode::PassThrough || g.children.iter().all(|c| plain(c, depth + 1)))
            && g.children.iter().any(|c| c.visible && moves(c, ids, depth + 1))
            && g.children.iter().all(|c| !c.visible || moves(c, ids, depth + 1))
    }
    fn walk(layers: &[Layer], ids: &[LayerId], out: &mut Vec<LayerId>, depth: usize) {
        for l in layers {
            if moves(l, ids, depth) {
                out.push(l.id);
            } else if let Some(c) = l.children().filter(|_| depth < MAX_DEPTH) {
                walk(c, ids, out, depth + 1);
            }
        }
    }
    let mut out = Vec::new();
    walk(&doc.layers, ids, &mut out, 0);
    // Moving layers nested past the depth limit still move, on their own.
    let reached = with_descendants(doc, &out);
    out.extend(ids.iter().filter(|id| !reached.contains(id)));
    out
}

/// Group `l` of `doc` composited once into a pixel layer (within `near`), as Merge Group leaves it,
/// for a live lifted drag: each frame then composites one layer instead of all of its own (a
/// mockup's base is often a group). A layer with a style likewise, its effects drawn once: a
/// frame drawing them again cost most of it (LED sign mockup: 40–170 ms a frame). Its pixels
/// shift as they are when it moves, as Free Transform's preview does. `None` for other layers, and
/// for a style a pixel layer can't stand in for: a mask that stays put while the pixels move, or
/// blending that depends on what is under the layer.
fn bake(doc: &Document, l: &photocraft_doc::Layer, near: Rect) -> Option<photocraft_doc::Layer> {
    let group = matches!(&l.content, photocraft_doc::LayerContent::Group(g) if g.artboard.is_none());
    let styled = photocraft_compose::effects::has_effects(l)
        && !matches!(l.content, photocraft_doc::LayerContent::Group(_) | photocraft_doc::LayerContent::Adjustment(_))
        && l.mask.as_ref().is_none_or(|m| m.linked)
        && l.vector_mask.as_ref().is_none_or(|v| v.linked)
        && l.advanced.is_default()
        && l.blend_if.is_default();
    if !group && !styled {
        return None;
    }
    let all = Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
    let rect = photocraft_compose::change_bounds(l, all).unwrap_or(near).intersect(&near);
    let mut alone = l.clone();
    alone.opacity = 1.0;
    alone.blend = photocraft_doc::BlendMode::Normal;
    alone.clipped = false;
    let mut tmp = doc.clone();
    tmp.layers = vec![alone].into();
    let fmt = doc.pixel_format();
    let fmt = photocraft_color::PixelFormat::new(fmt.mode, fmt.sample, true);
    let mut baked =
        photocraft_doc::Layer::new(l.name.clone(), photocraft_doc::LayerContent::Raster(photocraft_compose::composite_to_surface(&tmp, rect, fmt, None)));
    baked.id = l.id;
    baked.visible = l.visible;
    baked.opacity = l.opacity;
    baked.blend = if l.blend == photocraft_doc::BlendMode::PassThrough { photocraft_doc::BlendMode::Normal } else { l.blend };
    baked.clipped = l.clipped;
    Some(baked)
}

/// [`bake`] inside a group of a live lifted drag's unit that holds moving layers `ids` (a mockup's
/// base group holding the design): the layers under the clipping group of the lowest one become
/// one pixel layer (composited over nothing, as the frame is, they come out the same), and the
/// groups over it that hold no moving layer one each.
fn bake_inside(doc: &Document, layers: &mut Vec<photocraft_doc::Layer>, ids: &[LayerId], near: Rect, depth: usize) {
    const MAX_DEPTH: usize = 64;
    if depth > MAX_DEPTH {
        return;
    }
    let Some(first) = layers.iter().position(|l| holds_any(l, ids)) else { return };
    let mut lo = first;
    while lo > 0 && layers.get(lo).is_some_and(|l| l.clipped) {
        lo -= 1;
    }
    // Over the lowest moving layer, clipping group by clipping group (top down, so the indices
    // under stay put): one holding no moving layer, its base Normal, composites over what is under
    // it as a pixel layer of it would.
    let mut end = layers.len();
    while end > lo {
        let mut start = end - 1;
        while start > lo && layers.get(start).is_some_and(|l| l.clipped) {
            start -= 1;
        }
        let run = layers.get(start..end).unwrap_or_default();
        if run.iter().any(|l| holds_any(l, ids)) {
            for l in layers.get_mut(start..end).unwrap_or_default().iter_mut().filter(|l| !ids.contains(&l.id)) {
                if !holds_any(l, ids) {
                    if let Some(baked) = bake(doc, l, near) {
                        *l = baked;
                    }
                } else if let photocraft_doc::LayerContent::Group(g) = &mut l.content {
                    bake_inside(doc, &mut g.children, ids, near, depth + 1);
                }
            }
        } else if let [l] = run {
            if let Some(baked) = bake(doc, l, near)
                && let Some(slot) = layers.get_mut(start)
            {
                *slot = baked;
            }
        } else if run.first().is_some_and(|b| b.blend == photocraft_doc::BlendMode::Normal && !matches!(b.content, photocraft_doc::LayerContent::Adjustment(_)))
        {
            flatten(doc, layers, start..end, near);
        }
        end = start;
    }
    if lo >= 2 {
        flatten(doc, layers, 0..lo, near);
    }
}

/// The layers `range` of `layers` composited over nothing into one pixel layer in their place,
/// within `near` (it takes the first one's id).
fn flatten(doc: &Document, layers: &mut Vec<photocraft_doc::Layer>, range: std::ops::Range<usize>, near: Rect) {
    let all = Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
    let Some(id) = layers.get(range.clone()).and_then(|r| r.first()).map(|l| l.id) else { return };
    let at = range.start;
    let mut tmp = doc.clone();
    tmp.layers = layers.drain(range).collect();
    let rect =
        tmp.layers.iter().filter(|l| l.visible).fold(Rect::EMPTY, |r, l| r.union(&photocraft_compose::change_bounds(l, all).unwrap_or(near))).intersect(&near);
    let fmt = doc.pixel_format();
    let fmt = photocraft_color::PixelFormat::new(fmt.mode, fmt.sample, true);
    let mut flat =
        photocraft_doc::Layer::new("flattened", photocraft_doc::LayerContent::Raster(photocraft_compose::composite_to_surface(&tmp, rect, fmt, None)));
    flat.id = id;
    layers.insert(at, flat);
}

/// A `live` lifted drag's frame at `offset`: its unit composited with the moving layers `ids`
/// there, over the canvas area it covers, at about the view's resolution (`zoom` screen pixels a
/// document pixel; a zoomed-out view needs fewer).
fn live_frame(
    ctx: &egui::Context,
    l: &Lifted,
    offset: (i32, i32),
    zoom: f32,
    max_side: usize,
) -> Option<((i32, i32), Rect, crate::transform_tex::PreviewTextures)> {
    let (offset, rect, image, uv) = LiveJob::of(l, offset, zoom, max_side).run()?;
    Some((offset, rect, crate::transform_tex::PreviewTextures::new(ctx, "move-lifted-frame".into(), image, uv)))
}

/// What compositing a `live` frame needs, owned, so it can run on another thread.
struct LiveJob {
    solo: Arc<Document>,
    ids: Vec<LayerId>,
    rect: Rect,
    offset: (i32, i32),
    limit: usize,
}

impl LiveJob {
    fn of(l: &Lifted, offset: (i32, i32), zoom: f32, max_side: usize) -> Self {
        let rect = l.rect.union(&l.reach.translate(offset.0, offset.1)).intersect(&l.doc.bounds());
        let side = rect.width().max(rect.height()) as f32;
        let zoom = if zoom.is_finite() { zoom.clamp(0.0, 1.0) } else { 1.0 };
        let limit = ((side * zoom).ceil() as usize).clamp(1, max_side.max(1));
        Self { solo: l.solo.clone(), ids: l.frame_ids.clone(), rect, offset, limit }
    }

    fn run(self) -> Option<LiveImage> {
        if self.rect.is_empty() {
            return None;
        }
        let shown = photocraft_engine::layer_multi_cmds::moved_target(&self.solo, &self.ids, self.offset.0, self.offset.1, false).ok()?;
        let (image, uv) = crate::transform_tool::composite_image(&shown, self.rect, self.limit);
        Some((self.offset, self.rect, image, uv))
    }

    /// Composites the frame on a worker thread (inline in the browser, which has none); the
    /// canvas repaints when it arrives.
    fn spawn(self, ctx: &egui::Context) -> Option<std::sync::mpsc::Receiver<Option<LiveImage>>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let repaint = ctx.clone();
        let work = move || {
            let frame = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run())).unwrap_or(None);
            let _ = tx.send(frame);
            repaint.request_repaint();
        };
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::Builder::new().name("move-live-frame".into()).spawn(work).ok()?;
        #[cfg(target_arch = "wasm32")]
        work();
        Some(rx)
    }
}

/// The layers stacked over layer `top` in `layers` (and in each group holding it), which a lifted
/// drag draws over the moving layers so they stay under what covers them, whatever its blend
/// mode: drawn on their own, a Multiply or Screen layer previews close to how it blends. Not the
/// adjustment layers: over nothing they change nothing, so they stay in the document under the
/// drag (adjusting what is under them there).
fn layers_above(layers: &[photocraft_doc::Layer], top: LayerId, out: &mut Vec<LayerId>) -> bool {
    for (i, l) in layers.iter().enumerate() {
        if l.id == top || l.children().is_some_and(|c| layers_above(c, top, out)) {
            let over = layers.get(i + 1..).unwrap_or_default();
            out.extend(over.iter().filter(|l| !matches!(l.content, photocraft_doc::LayerContent::Adjustment(_))).map(|l| l.id));
            return true;
        }
    }
    false
}

/// `doc` without the moving layers `ids` and the layers over them (`above`), which a lifted drag
/// draws over it.
fn hide_lifted(mut doc: Document, ids: &[LayerId], above: &[LayerId]) -> Document {
    crate::transform_tool::hide_ids(&mut doc.layers, above);
    for id in ids {
        if let Some(l) = doc.layer_mut(*id) {
            l.visible = false;
        }
    }
    doc
}

/// A lifted drag's moving layers at the pointer and the layers over them, over the document
/// the canvas drew without them. Image content, drawn as the transform preview is (under the
/// grid and guides).
pub(crate) fn draw_content(app: &mut PhotocraftApp, painter: &egui::Painter, xf: &crate::canvas::ViewXform, idx: usize) {
    let Some(st) = app.session.documents().get(idx).filter(|_| app.session.active_index() == Some(idx)) else { return };
    let (doc_id, revision, size) = (st.doc.id, st.revision, [st.doc.size.width, st.doc.size.height]);
    let drag = app.move_preview.as_ref().filter(|p| p.lifted.is_some() && p.shown.is_some()).and_then(|p| p.offsets.last().copied());
    if let Some(offset) = drag {
        let Some(mut l) = app.move_preview.as_mut().and_then(|p| p.lifted.take()) else { return };
        l.ready = l.ready || !redrawing(app, doc_id, size, l.hole);
        let at = if l.ready { offset } else { (0, 0) };
        draw_lifted(app, painter, xf, &mut l, at, false);
        if let Some(p) = app.move_preview.as_mut() {
            p.lifted = Some(l);
        }
        return;
    }
    let Some(mut r) = app.move_release.take() else { return };
    if r.doc != doc_id || r.committed != revision {
        return;
    }
    let pass = painter.ctx().cumulative_pass_nr();
    if r.pass.is_some_and(|p| p < pass) && !redrawing(app, doc_id, size, r.area) {
        return;
    }
    r.pass.get_or_insert(pass);
    draw_lifted(app, painter, xf, &mut r.lifted, r.offset, true);
    app.move_release = Some(r);
}

/// Whether the canvas of document `doc` (`size`) may still show an earlier state over `area`
/// (anywhere: `None`): a background redraw has blocks there still to come, or a page there is
/// waiting for its replacement.
fn redrawing(app: &PhotocraftApp, doc: DocId, size: [u32; 2], area: Option<Rect>) -> bool {
    super::background_redraw::pending_over(app, doc, area) || super::viewport_pages::stale_over(app, doc, size, area)
}

/// Lifted drag `l`'s moving layers at offset `at`, and the layers over them, over the canvas.
/// With `exact`, a live frame at another offset is composited at once rather than in the
/// background (a release draws the layers where they landed).
fn draw_lifted(app: &mut PhotocraftApp, painter: &egui::Painter, xf: &crate::canvas::ViewXform, l: &mut Lifted, at: (i32, i32), exact: bool) {
    let ctx = painter.ctx();
    let output = crate::monitor_status::view_display(app, ctx);
    let max_side = ctx.input(|i| i.max_texture_side).max(app.gpu.as_ref().map_or(1, |g| g.max_texture_side()));
    let zoom = xf.zoom * ctx.pixels_per_point();
    let doc = l.doc.clone();
    if l.textures.is_none() {
        let t0 = crate::gpu_canvas::now_ms();
        let moving = (!l.live).then(|| {
            let (image, uv) = crate::transform_tool::composite_image(&l.solo, l.rect, max_side);
            crate::transform_tex::PreviewTextures::new(ctx, "move-lifted".into(), image, uv)
        });
        let above = crate::transform_tool::Above::of(ctx, "move-lifted-above".into(), &doc, l.above.clone(), max_side);
        l.textures = Some((moving, above));
        app.perf.span("move lift", crate::gpu_canvas::now_ms() - t0);
    }
    if l.live {
        // A frame the worker finished.
        if let Some(rx) = &l.running {
            match rx.try_recv() {
                Ok(frame) => {
                    l.running = None;
                    if let Some((o, r, image, uv)) = frame {
                        l.frame = Some((o, r, crate::transform_tex::PreviewTextures::new(ctx, "move-lifted-frame".into(), image, uv)));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => l.running = None,
            }
        }
        if l.frame.as_ref().map(|f| f.0) != Some(at) {
            if l.frame.is_none() || exact {
                // The first frame at once: until it is drawn the canvas lacks the unit.
                let t0 = crate::gpu_canvas::now_ms();
                l.frame = live_frame(ctx, l, at, zoom, max_side);
                app.perf.span("move lift frame", crate::gpu_canvas::now_ms() - t0);
            } else if l.running.is_none() {
                // The rest off the UI thread, one at a time, each at the pointer's latest offset:
                // the drag keeps up with the pointer while the frame catches up.
                l.running = LiveJob::of(l, at, zoom, max_side).spawn(ctx);
            }
        }
    }
    let (display, _) = crate::canvas::canvas_display(app, &doc, output);
    let Some((moving, above)) = &l.textures else { return };
    // A live frame is composited at its offset (and maybe below full resolution); the textures of
    // the moving layers are shifted to it.
    let drawn = match (&l.frame, moving) {
        (Some((_, r, texture)), _) if l.live => Some((texture, *r)),
        (_, Some(texture)) if !l.live => Some((texture, l.rect.translate(at.0, at.1))),
        _ => None,
    };
    if let Some((texture, r)) = drawn {
        let scale = r.width() as f32 / texture.size()[0].max(1) as f32;
        let (tex, uv) = texture.pick_display(ctx, zoom, scale, false, display.as_deref());
        let mut mesh = egui::Mesh::with_texture(tex);
        for (x, y, u, v) in [(r.x0, r.y0, 0.0, 0.0), (r.x1, r.y0, uv[0], 0.0), (r.x1, r.y1, uv[0], uv[1]), (r.x0, r.y1, 0.0, uv[1])] {
            mesh.vertices.push(egui::epaint::Vertex { pos: egui::pos2(x as f32, y as f32), uv: egui::pos2(u, v), color: egui::Color32::WHITE });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        let size = [doc.size.width as f32, doc.size.height as f32];
        painter.add(crate::transform_tool::clip_to_canvas(mesh, size, |p| xf.to_screen(p.x, p.y)));
    }
    above.draw(painter, xf, display.as_deref());
}

/// Where shape layer `l` paints, effects included, not cut at the canvas as its rendered pixels
/// are: a drag brings the rest of it into view (#3946). `None` for other layers.
fn shape_reach(l: &photocraft_doc::Layer, canvas: Rect) -> Option<Rect> {
    let photocraft_doc::LayerContent::Shape(sh) = &l.content else { return None };
    let b = photocraft_vector::CompiledShape::new(sh, photocraft_vector::DEFAULT_TOLERANCE, canvas).bounds()?;
    let m = if photocraft_compose::effects::has_effects(l) { photocraft_compose::effects::margin(l) } else { 0 };
    Some(b.inflate(m))
}

/// `ids` and every layer inside them (groups move their contents).
pub(crate) fn with_descendants(doc: &Document, ids: &[LayerId]) -> Vec<LayerId> {
    let walk = doc.walk();
    let roots: Vec<_> = walk.iter().filter(|(_, _, l)| ids.contains(&l.id)).map(|(p, _, _)| p.as_slice()).collect();
    walk.iter().filter(|(p, _, _)| roots.iter().any(|r| p.starts_with(r))).map(|(_, _, l)| l.id).collect()
}

/// Where the canvas shows layer `id` of document `doc` at `revision` relative to where it is: the
/// offset of the latest Move drag frame drawn ([`display_doc`]) when the layer moves with the drag,
/// so its Layer Edges outline moves in lockstep with its pixels (#2413). `None` when it shows
/// where it is.
pub(crate) fn shown_layer_offset(app: &PhotocraftApp, doc: DocId, revision: u64, id: LayerId) -> Option<(i32, i32)> {
    let p = app.move_preview.as_ref().filter(|p| p.doc == doc && p.revision == revision && !p.floating && p.shown.is_some())?;
    if !p.moving.contains(&id) {
        return None;
    }
    p.offsets.last().copied()
}

/// A floating selection's offset plus a drag of it in progress (`canvas::selection_drag_delta`).
pub(crate) fn floating_offset(app: &PhotocraftApp) -> Option<(i32, i32)> {
    let f = photocraft_engine::float_cmds::floating(app.session.active()?)?;
    let d = crate::canvas::selection_drag_delta(app).unwrap_or((0, 0));
    Some((f.offset.0 + d.0, f.offset.1 + d.1))
}

/// The document shown while a selection floats: the cut piece at its offset, over the cut-out
/// layer. Only the piece's area changes between offsets, so each move costs the piece, not the
/// layer.
fn floating_doc(app: &mut PhotocraftApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    let offset = floating_offset(app)?;
    let st = app.session.documents().get(idx)?;
    let f = photocraft_engine::float_cmds::floating(st)?;
    let (doc_id, revision) = (st.doc.id, st.revision);
    let fresh = app.move_preview.as_ref().is_some_and(|p| p.doc == doc_id && p.revision == revision && p.floating);
    if !fresh {
        let bounds = st.doc.selection.as_ref().map(|s| s.content_bounds());
        let canvas = st.doc.bounds();
        app.move_preview = Some(MovePreview {
            doc: doc_id,
            revision,
            ids: vec![f.layer],
            moving: Vec::new(),
            bounds,
            canvas,
            offsets: Vec::new(),
            shown: None,
            floating: true,
            lifted: None,
            too_big: false,
            pattern: false,
        });
    }
    if offset == (0, 0) && app.move_preview.as_ref().is_none_or(|p| p.offsets.is_empty()) {
        return None;
    }
    let st = app.session.documents().get(idx)?;
    let shown = app.move_preview.as_ref()?.offsets.last() != Some(&offset);
    if shown {
        let t0 = crate::gpu_canvas::now_ms();
        let d = photocraft_engine::float_cmds::displayed(st, crate::canvas::selection_drag_delta(app).unwrap_or((0, 0)))?;
        let d = photocraft_engine::mode_cmds::display_document(&d).unwrap_or(d);
        let p = app.move_preview.as_mut()?;
        p.shown = Some(Arc::new(d));
        p.offsets.push(offset);
        app.perf.span("floating preview", crate::gpu_canvas::now_ms() - t0);
    }
    let p = app.move_preview.as_ref()?;
    Some((p.shown.clone()?, p.key()))
}

/// What changed between preview (or document) key `seen` and `now` of the current Move drag on
/// document `doc` at `revision`: where the moving layers were in both. `None` when either key
/// isn't one of this drag's (the canvas then recomposites everything).
pub(crate) fn damage(app: &PhotocraftApp, doc: DocId, revision: u64, seen: u64, now: u64) -> Option<Rect> {
    let p = app.move_preview.as_ref().filter(|p| p.doc == doc && p.revision == revision)?;
    if seen == now || (seen < BASE && seen != 0) || (now < BASE && now != 0) {
        return None;
    }
    if let Some(l) = &p.lifted {
        // The document and the document under the drag, either way: where the layers it hides are.
        return if (seen, now) == (0, LIFTED) || (seen, now) == (LIFTED, 0) { l.hole } else { None };
    }
    let (a, b) = (p.area(p.offset_of(seen)?)?, p.area(p.offset_of(now)?)?);
    Some(if a.is_empty() {
        b
    } else if b.is_empty() {
        a
    } else {
        a.union(&b)
    })
}

/// What changed between the document under a released lifted drag (`seen`: its revision and
/// [`LIFTED`]) and the document its release committed (`now`, the document itself) on document
/// `doc`: where the layers it hid are and what the move changed ([`Released::area`]). `None` for
/// anything else (the canvas then redraws everything).
pub(crate) fn release_damage(app: &PhotocraftApp, doc: DocId, seen: (u64, u64), now: (u64, u64)) -> Option<Rect> {
    let r = app.move_release.as_ref().filter(|r| r.doc == doc)?;
    if seen == (r.revision, LIFTED) && now == (r.committed, 0) { r.area } else { None }
}

/// Whether the canvas shows a Move drag's layers at the pointer.
pub(crate) fn showing(app: &PhotocraftApp) -> bool {
    app.move_preview.as_ref().is_some_and(|p| p.shown.is_some())
}

/// Whether `key` is a Move drag preview key.
pub(crate) fn is_preview_key(key: u64) -> bool {
    key > BASE && key < BASE << 1
}

/// Does a Move drag of whole layers take the selection along? With several layers selected, as
/// in Photoshop (#7538): their selected pixels can't float, so the layers move and the marching
/// ants follow them.
pub(crate) fn carries_selection(app: &PhotocraftApp) -> bool {
    app.session.active().is_some_and(|st| st.doc.selection.is_some() && st.selected_layers().len() > 1)
}

/// Release: one `layer.translate` by the drag's offset. The canvas already shows the result, so
/// its caches are told it showed the document: the command's damage rect refreshes that area.
pub(crate) fn finish(app: &mut PhotocraftApp, dx: f64, dy: f64) {
    // Within the range the preview and the ΔX/ΔY readout show (`drag_offset`), so the release
    // commits the offset they showed even at the lowest zoom of a huge document.
    let (dx, dy) = (dx.clamp(-1e7, 1e7), dy.clamp(-1e7, 1e7));
    // The raw drag, including a whole number of canvases. `layer.translate` drops that only
    // when every target is raster samples folding back onto themselves.
    let at = (dx as i32, dy as i32);
    let pattern = app.ui.view.pattern_preview;
    let shown = app.move_preview.take().filter(|p| p.shown.is_some() && p.offsets.last() == Some(&at) && p.pattern == pattern);
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    // `nest`: a layer dropped on another artboard joins it (Photoshop's auto-nesting).
    let Ok(result) =
        app.run("layer.translate", pattern_wrap(app, json!({"dx": dx, "dy": dy, "selection": carries_selection(app), "nest": app.ui.artboard_tool.auto_nest})))
    else {
        return;
    };
    // A layer that changed board is clipped by its new board, not the old one the preview showed:
    // the canvas composites the result whole.
    let Some(mut p) = shown.filter(|_| result.get("nested").is_none()) else { return };
    let Some(mut lifted) = p.lifted.take() else {
        crate::canvas::shown_as_document(app, p.doc, is_preview_key);
        return;
    };
    // A lifted drag showed the document without the moving layers: the canvas redraws where they
    // were and what the move changed (`release_damage`), and they are drawn where they landed
    // until it has (`draw_content`).
    let Some(st) = app.session.documents().iter().find(|st| st.doc.id == p.doc) else { return };
    let moved = st.last_damage.filter(|_| st.damage_from() <= p.revision);
    let area = lifted.hole.zip(moved).map(|(h, d)| h.union(&d));
    // A frame still compositing would come back at an earlier offset.
    lifted.running = None;
    app.move_release = Some(Released { doc: p.doc, revision: p.revision, committed: st.revision, offset: at, area, lifted, pass: None });
}

#[cfg(test)]
mod tests;

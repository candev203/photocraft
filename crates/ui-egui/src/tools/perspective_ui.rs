//! Edit › Perspective Warp on the canvas.
//!
//! **Layout** mode: drag on the image to draw a plane, drag its corners onto the image's
//! perspective lines; a corner dropped near another plane's corner snaps to it, which links the
//! planes along that edge. **Warp** mode: drag corners (linked corners move together) and the
//! image follows; the options bar straightens near-vertical / near-horizontal edges. ↩ / Commit
//! runs `edit.perspectiveWarp` with the planes. The preview is the layer texture on a 40×40 mesh
//! pushed through the same piecewise-homography map the engine uses. Double-clicking a smart
//! object's Perspective Warp filter re-opens it in Warp mode with its recorded planes, on the
//! smart object as rendered below that filter; Commit updates the filter
//! (`layer.smartFilter.setParams`) instead of adding another (as in Photoshop).
//! ⌘Z / ⌘⇧Z undo and redo the session's own edits (planes drawn, corners dragged, straightened,
//! removed, the mode switched), as in Photoshop; the document's history is untouched until Commit.

use std::sync::Arc;

use egui::{Color32, Pos2, Stroke, TextureHandle, pos2};
use photocraft_algo::perspective::{PerspectiveMap, Plane, Straighten, linked_corners, plane_point, straighten};
use photocraft_doc::{DocId, Document, LayerId};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, ViewXform};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PerspMode {
    Layout,
    Warp,
}

enum Drag {
    NewPlane {
        start: [f64; 2],
        cur: [f64; 2],
    },
    /// Linked corners being moved, the pointer offset from the corner, and the planes before the
    /// drag (one undo step when it changes them).
    Corner {
        group: Vec<(usize, usize)>,
        offset: [f64; 2],
        before: Vec<Plane>,
    },
}

/// The session state one undo step puts back.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    planes: Vec<Plane>,
    mode: PerspMode,
}

/// Undo steps a session keeps; the oldest go first.
const MAX_UNDO: usize = 200;

pub struct PerspSession {
    pub key: u64,
    /// Document this session belongs to (#5115).
    pub document: DocId,
    pub layer: LayerId,
    command: String,
    bounds: Rect,
    pub planes: Vec<Plane>,
    pub mode: PerspMode,
    drag: Option<Drag>,
    texture: TextureHandle,
    /// The layer's opacity × fill (0 when hidden), kept current by `distort_ui::follow_edits`.
    pub(crate) opacity: f32,
    pub preview_doc: Arc<Document>,
    /// The document revision `preview_doc` and `opacity` were taken from.
    pub(crate) revision: u64,
    /// Preview mesh: (screen-independent destination points) for a 40×40 grid over `bounds`.
    grid: Vec<[f64; 2]>,
    /// Per preview cell (row-major): its source lies inside a plane, so it draws over cells
    /// extended outside the planes, as the engine renders it.
    front: Vec<bool>,
    /// The smart filter being edited (double-click in the Layers panel), whose params Commit
    /// replaces; `None` for a new warp.
    pub smart_filter: Option<usize>,
    /// The recorded filter had a `straighten` param, already applied to `planes`: Commit clears it
    /// so it isn't applied twice.
    clear_straighten: bool,
    /// The session's own edits (⌘Z / ⌘⇧Z).
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

const GRID: usize = 40;

impl PerspSession {
    pub fn describe(&self) -> Value {
        json!({"document": self.document.0, "layer": self.layer.0, "mode": self.mode, "planes": self.planes, "smartFilter": self.smart_filter})
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { planes: self.planes.clone(), mode: self.mode }
    }

    /// One undo step back to `before`, when the session has changed since.
    fn record(&mut self, before: Snapshot) {
        if before != self.snapshot() {
            if self.undo.len() >= MAX_UNDO {
                self.undo.remove(0);
            }
            self.undo.push(before);
            self.redo.clear();
        }
    }

    /// Run `change` as one undo step.
    fn edit(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.snapshot();
        change(self);
        self.record(before);
    }

    fn restore(&mut self, to: Snapshot) {
        self.planes = to.planes;
        self.mode = to.mode;
        // A drag holds indices into the planes it started on (#952).
        self.drag = None;
        self.update_grid();
    }

    /// ⌘Z: the last edit undone. False when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(to) = self.undo.pop() else { return false };
        self.redo.push(self.snapshot());
        self.restore(to);
        true
    }

    /// ⌘⇧Z: the last undone edit redone. False when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(to) = self.redo.pop() else { return false };
        self.undo.push(self.snapshot());
        self.restore(to);
        true
    }

    fn update_grid(&mut self) {
        let b = self.bounds;
        let map = if self.mode == PerspMode::Warp { PerspectiveMap::new(&self.planes) } else { None };
        self.grid.clear();
        for j in 0..=GRID {
            for i in 0..=GRID {
                let x = f64::from(b.x0) + f64::from(b.width()) * i as f64 / GRID as f64;
                let y = f64::from(b.y0) + f64::from(b.height()) * j as f64 / GRID as f64;
                let (u, v) = map.as_ref().map_or((x, y), |m| m.map(x, y));
                self.grid.push([u, v]);
            }
        }
        self.front.clear();
        for j in 0..GRID {
            for i in 0..GRID {
                let x = f64::from(b.x0) + f64::from(b.width()) * (i as f64 + 0.5) / GRID as f64;
                let y = f64::from(b.y0) + f64::from(b.height()) * (j as f64 + 0.5) / GRID as f64;
                self.front.push(map.as_ref().is_some_and(|m| m.covers(x, y)));
            }
        }
    }

    fn corners(&self, p: usize) -> &[[f64; 2]; 4] {
        if self.mode == PerspMode::Layout { &self.planes[p].src } else { &self.planes[p].dst }
    }

    fn corner_at(&self, p: [f64; 2], tol: f64) -> Option<(usize, usize)> {
        let mut best = None;
        let mut bd = tol;
        for pi in 0..self.planes.len() {
            for (ci, c) in self.corners(pi).iter().enumerate() {
                let d = (c[0] - p[0]).hypot(c[1] - p[1]);
                if d <= bd {
                    bd = d;
                    best = Some((pi, ci));
                }
            }
        }
        best
    }

    fn snap(&self, p: [f64; 2], tol: f64, skip: &[(usize, usize)]) -> [f64; 2] {
        for (pi, pl) in self.planes.iter().enumerate() {
            for (ci, c) in pl.src.iter().enumerate() {
                if !skip.contains(&(pi, ci)) && (c[0] - p[0]).hypot(c[1] - p[1]) <= tol {
                    return *c;
                }
            }
        }
        p
    }

    fn set_corner(&mut self, group: &[(usize, usize)], p: [f64; 2]) {
        let layout = self.mode == PerspMode::Layout;
        for &(pi, ci) in group {
            let Some(pl) = self.planes.get_mut(pi) else { continue };
            if layout && let Some(c) = pl.src.get_mut(ci) {
                *c = p;
            }
            if let Some(c) = pl.dst.get_mut(ci) {
                *c = p;
            }
        }
    }
}

pub fn begin(app: &mut PhotocraftApp, ctx: &egui::Context, command: &str) -> Result<(), String> {
    if let Some(why) = app.session.disabled_reason(command) {
        return Err(why);
    }
    if app.ui.transform.is_some() {
        return Err("finish Free Transform first".into());
    }
    let (layer, surface, _) = crate::distort_ui::active_pixels(app)?;
    open_on(app, ctx, command, layer, &surface, Vec::new(), None, false)?;
    app.ui.status = tl!("Perspective Warp: draw planes along the image's perspective, then switch to Warp").into();
    Ok(())
}

/// Re-opens the Perspective Warp smart filter `index` of smart object `layer` (double-click in
/// the Layers panel): Warp mode with its recorded planes, on the smart object as rendered below
/// that filter. Commit updates the filter instead of adding another.
pub fn open_smart_filter(app: &mut PhotocraftApp, ctx: &egui::Context, layer: LayerId, index: usize) -> Result<(), String> {
    use photocraft_engine::distort_cmds::{PERSPECTIVE, PERSPECTIVE_SMART, perspective_params};
    if app.ui.transform.is_some() {
        return Err("finish Free Transform first".into());
    }
    let st = app.session.active().ok_or("no document")?;
    let Some(photocraft_doc::LayerContent::Smart(sm)) = st.doc.layer(layer).map(|l| &l.content) else {
        return Err("the layer is not a smart object".into());
    };
    let filter = sm.smart_filters.get(index).ok_or("no such smart filter")?;
    if filter.command != PERSPECTIVE && filter.command != PERSPECTIVE_SMART {
        return Err("the smart filter is not a Perspective Warp filter".into());
    }
    let command = filter.command.clone();
    let planes = perspective_params(&command, &filter.params).map_err(|e| e.to_string())?;
    let clear_straighten = filter.params.get("straighten").is_some_and(|v| !v.is_null());
    let surface = photocraft_engine::smart_cmds::render_below_filter(&st.doc, sm, index)
        .map_err(|e| e.to_string())?
        .ok_or("the smart object's contents are unavailable (missing linked file?)")?;
    open_on(app, ctx, &command, layer, &surface, planes, Some(index), clear_straighten)?;
    app.ui.status = tl!("Perspective Warp: drag the pins to adjust the warp, or switch to Layout").into();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn open_on(
    app: &mut PhotocraftApp,
    ctx: &egui::Context,
    command: &str,
    layer: LayerId,
    surface: &photocraft_raster::Surface,
    planes: Vec<Plane>,
    smart_filter: Option<usize>,
    clear_straighten: bool,
) -> Result<(), String> {
    let st = app.session.active().ok_or("no document")?;
    let l = st.doc.layer(layer).ok_or("no layer")?;
    let bounds = surface.content_bounds();
    if bounds.is_empty() {
        return Err("Could not use Perspective Warp: the layer is empty".into());
    }
    let opacity = if l.visible { l.opacity * l.fill_opacity } else { 0.0 };
    let revision = st.revision;
    let preview_doc = crate::distort_ui::without_layer(&st.doc, layer);
    let key = app.ui.alloc_id();
    let texture = ctx.load_texture(format!("persp-{key}"), crate::distort_ui::surface_image(surface, bounds, 2048), egui::TextureOptions::LINEAR);
    let mode = if planes.is_empty() { PerspMode::Layout } else { PerspMode::Warp };
    let mut s = PerspSession {
        key,
        document: st.doc.id,
        layer,
        command: command.to_string(),
        bounds,
        planes,
        mode,
        drag: None,
        texture,
        opacity,
        preview_doc,
        revision,
        grid: Vec::new(),
        front: Vec::new(),
        smart_filter,
        clear_straighten,
        undo: Vec::new(),
        redo: Vec::new(),
    };
    s.update_grid();
    app.distort.perspective = Some(s);
    Ok(())
}

/// Commit: runs the command with the planes (one history step), or, when editing a smart
/// filter, replaces that filter's planes. A failed command's error shows in the status bar.
pub fn commit(app: &mut PhotocraftApp) {
    let Some(s) = app.distort.perspective.take() else { return };
    if let Some(index) = s.smart_filter {
        // Planes removed in Layout: keep the filter as it was (Delete Smart Filter removes it).
        if s.planes.is_empty() {
            return;
        }
        let mut params = json!({"planes": s.planes});
        if s.clear_straighten {
            params["straighten"] = Value::Null;
        }
        let _ = app.run("layer.smartFilter.setParams", json!({"layer": s.layer.0, "index": index, "params": params}));
        return;
    }
    if s.planes.is_empty() || PerspectiveMap::is_identity(&s.planes) {
        return;
    }
    let _ = app.run(&s.command, json!({"planes": s.planes, "layer": s.layer.0}));
}

/// A plane being drawn or a corner being dragged: held past the canvas edge, it scrolls the view
/// toward the pointer (`canvas_autoscroll`), so a plane can reach past what is on screen, as in
/// Photoshop. The drag lives here, not in `app.drag`, so it needs its own way into the scroll.
pub fn dragging(app: &PhotocraftApp) -> bool {
    app.distort.perspective.as_ref().is_some_and(|s| s.drag.is_some())
}

/// Edit › Undo / Redo while the mode is open step its own edits, as ⌘Z / ⌘⇧Z do: the document's
/// history under it stays as it is until Commit. `None` when the mode isn't open or for any other
/// command.
pub fn intercept(app: &mut PhotocraftApp, id: &str) -> Option<Result<Value, String>> {
    let s = app.distort.perspective.as_mut()?;
    let stepped = match id {
        "edit.undo" => s.undo(),
        "edit.redo" => s.redo(),
        _ => return None,
    };
    Some(Ok(json!({"perspective": stepped})))
}

/// Whether Edit › Undo / Redo can step the open mode's edits (`None`: not open, or another command).
pub fn is_enabled(app: &PhotocraftApp, id: &str) -> Option<bool> {
    let s = app.distort.perspective.as_ref()?;
    match id {
        "edit.undo" => Some(!s.undo.is_empty()),
        "edit.redo" => Some(!s.redo.is_empty()),
        _ => None,
    }
}

fn set_mode(s: &mut PerspSession, m: PerspMode) {
    s.edit(|s| {
        s.mode = m;
        if m == PerspMode::Warp {
            // Linked corners share one position from here on.
            photocraft_algo::perspective::unify(&mut s.planes);
        }
        // A drag holds the corners of the mode it started in.
        s.drag = None;
        s.update_grid();
    });
}

/// Control channel: `edit.perspectiveWarp {"ui": {...}}` while the mode is active.
pub fn control(app: &mut PhotocraftApp, ui: &Value) -> Result<Value, String> {
    if ui.get("commit").and_then(Value::as_bool) == Some(true) {
        commit(app);
        return Ok(json!({"committed": true}));
    }
    if ui.get("cancel").and_then(Value::as_bool) == Some(true) {
        app.distort.perspective = None;
        return Ok(json!({"cancelled": true}));
    }
    let s = app.distort.perspective.as_mut().ok_or(tl!("Perspective Warp is not active"))?;
    if let Some(m) = ui.get("mode").and_then(Value::as_str) {
        set_mode(s, if m == "warp" { PerspMode::Warp } else { PerspMode::Layout });
    }
    if let Some(p) = ui.get("planes") {
        let planes: Vec<Plane> = serde_json::from_value(p.clone()).map_err(|e| format!("bad planes: {e}"))?;
        s.edit(|s| {
            s.planes = planes;
            // A corner drag holds (plane, corner) indices into the old list (#952).
            s.drag = None;
            s.update_grid();
        });
    }
    if let Some(st) = ui.get("straighten").and_then(Value::as_str) {
        let m = Straighten::parse(st).ok_or("straighten: horizontal|vertical|auto")?;
        s.edit(|s| {
            straighten(&mut s.planes, m);
            s.update_grid();
        });
    }
    if ui.get("undo").and_then(Value::as_bool) == Some(true) {
        s.undo();
    }
    if ui.get("redo").and_then(Value::as_bool) == Some(true) {
        s.redo();
    }
    Ok(s.describe())
}

pub fn pointer(app: &mut PhotocraftApp, ev: ToolEvent, _mods: egui::Modifiers) {
    let tol = crate::distort_ui::tolerance(app);
    let Some(s) = app.distort.perspective.as_mut() else { return };
    match ev {
        ToolEvent::Down { x, y, .. } => {
            let p = [x, y];
            if let Some((pi, ci)) = s.corner_at(p, tol) {
                let c = s.corners(pi)[ci];
                // Move every corner linked to this one.
                let group = linked_corners(&s.planes).into_iter().find(|g| g.contains(&(pi, ci))).unwrap_or_else(|| vec![(pi, ci)]);
                s.drag = Some(Drag::Corner { group, offset: [c[0] - x, c[1] - y], before: s.planes.clone() });
            } else if s.mode == PerspMode::Layout {
                let start = s.snap(p, tol, &[]);
                s.drag = Some(Drag::NewPlane { start, cur: p });
            }
        }
        ToolEvent::Move { x, y, .. } => match &mut s.drag {
            Some(Drag::NewPlane { cur, .. }) => *cur = [x, y],
            Some(Drag::Corner { group, offset, .. }) => {
                let group = group.clone();
                let mut q = [x + offset[0], y + offset[1]];
                if s.mode == PerspMode::Layout {
                    q = s.snap(q, tol, &group);
                }
                s.set_corner(&group, q);
                if s.mode == PerspMode::Warp {
                    s.update_grid();
                }
            }
            None => {}
        },
        ToolEvent::Up { x, y } => {
            match s.drag.take() {
                Some(Drag::NewPlane { start, .. }) => {
                    let end = s.snap([x, y], tol, &[]);
                    let (x0, y0, x1, y1) = (start[0].min(end[0]), start[1].min(end[1]), start[0].max(end[0]), start[1].max(end[1]));
                    if x1 - x0 > 4.0 && y1 - y0 > 4.0 {
                        // Keep the snapped corners exact.
                        let mut q = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
                        for c in q.iter_mut() {
                            *c = s.snap(*c, tol, &[]);
                        }
                        s.edit(|s| s.planes.push(Plane::identity(q)));
                    }
                }
                Some(Drag::Corner { group, offset, before }) => {
                    let mut q = [x + offset[0], y + offset[1]];
                    if s.mode == PerspMode::Layout {
                        q = s.snap(q, tol, &group);
                    }
                    s.set_corner(&group, q);
                    let mode = s.mode;
                    s.record(Snapshot { planes: before, mode });
                }
                None => {}
            }
            s.update_grid();
        }
    }
}

/// The warped pixels: image content, drawn under the grid and guides like the document so a
/// guide stays visible across the layer being warped (#7781). The planes and pins are [`draw`].
pub fn draw_content(s: &PerspSession, painter: &egui::Painter, xf: &ViewXform) {
    let scr = |p: [f64; 2]| xf.to_screen(p[0] as f32, p[1] as f32);
    let mut mesh = egui::Mesh::with_texture(s.texture.id());
    let tint = Color32::from_white_alpha((s.opacity.clamp(0.0, 1.0) * 255.0) as u8);
    for j in 0..=GRID {
        for i in 0..=GRID {
            let p = s.grid[j * (GRID + 1) + i];
            mesh.vertices.push(egui::epaint::Vertex { pos: scr(p), uv: pos2(i as f32 / GRID as f32, j as f32 / GRID as f32), color: tint });
        }
    }
    // Cells extended outside the planes first, so the planes' own content covers them where the
    // map folds one onto the other (as `perspective_surface` renders it).
    for on_top in [false, true] {
        for j in 0..GRID {
            for i in 0..GRID {
                if s.front.get(j * GRID + i).copied().unwrap_or(false) != on_top {
                    continue;
                }
                let a = (j * (GRID + 1) + i) as u32;
                mesh.add_triangle(a, a + 1, a + GRID as u32 + 2);
                mesh.add_triangle(a, a + GRID as u32 + 2, a + GRID as u32 + 1);
            }
        }
    }
    painter.add(mesh);
}

/// The planes, their grids and pins over the warped pixels ([`draw_content`]) and the guides.
pub fn draw(s: &PerspSession, painter: &egui::Painter, xf: &ViewXform) {
    let scr = |p: [f64; 2]| xf.to_screen(p[0] as f32, p[1] as f32);
    let accent = crate::theme::Tokens::get(painter.ctx()).accent;
    let warp = s.mode == PerspMode::Warp;
    for p in &s.planes {
        // Plane grid at thirds (like Photoshop's), then the outline.
        let thin = Stroke::new(0.75, Color32::from_rgba_unmultiplied(255, 255, 255, 150));
        for k in 1..3 {
            let t = k as f64 / 3.0;
            painter.line_segment([scr(plane_point(p, t, 0.0, warp)), scr(plane_point(p, t, 1.0, warp))], thin);
            painter.line_segment([scr(plane_point(p, 0.0, t, warp)), scr(plane_point(p, 1.0, t, warp))], thin);
        }
        let q = if warp { &p.dst } else { &p.src };
        let pts: Vec<Pos2> = q.iter().map(|c| scr(*c)).collect();
        painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(1.5, accent)));
        for c in pts {
            painter.circle_filled(c, 4.5, Color32::WHITE);
            painter.circle_stroke(c, 4.5, Stroke::new(1.25, accent));
        }
    }
    if let Some(Drag::NewPlane { start, cur }) = &s.drag {
        let r = egui::Rect::from_two_pos(scr(*start), scr(*cur));
        painter.rect_stroke(r, 0.0, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
    }
}

pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let Some(s) = app.distort.perspective.as_mut() else { return };
    if crate::widgets::pill_tab(ui, "Layout", s.mode == PerspMode::Layout).clicked() {
        set_mode(s, PerspMode::Layout);
    }
    if crate::widgets::pill_tab(ui, "Warp", s.mode == PerspMode::Warp).clicked() && !s.planes.is_empty() {
        set_mode(s, PerspMode::Warp);
    }
    crate::widgets::vline(ui, 22.0);
    if s.mode == PerspMode::Warp {
        for (label, tip, m) in [
            (tl!("Straighten"), tl!("Automatically straighten near-vertical line segments"), Straighten::Vertical),
            (tl!("Level"), tl!("Automatically level near-horizontal line segments"), Straighten::Horizontal),
            (tl!("Both"), tl!("Automatically straighten and level"), Straighten::Auto),
        ] {
            if ui.button(tl!(&label)).on_hover_text(tip).clicked() {
                s.edit(|s| {
                    straighten(&mut s.planes, m);
                    s.update_grid();
                });
            }
        }
    } else {
        ui.label(crate::i18n::trn(crate::i18n::current(), s.planes.len() as u64, "{n} plane", "{n} planes"));
        if ui.button(tl!("Remove Planes")).clicked() {
            s.edit(|s| {
                s.planes.clear();
                s.drag = None;
                s.update_grid();
            });
        }
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if crate::widgets::primary_button(ui, "✓", 32.0)
            .on_hover_text(crate::i18n::fmt(tl!("Commit Perspective Warp ({key})"), &[("key", &crate::shortcuts::pretty("Enter"))]))
            .clicked()
        {
            commit(app);
        } else if crate::widgets::secondary_button(ui, "⊘", 32.0).on_hover_text(tl!("Cancel (Esc)")).clicked() {
            app.distort.perspective = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_snaps_planes_then_warp_and_commit() {
        let ctx = egui::Context::default();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 200, "height": 120, "depth": 8})).unwrap();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.session
            .edit("paint", |doc, active| {
                doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(10, 10, 190, 110), &[0.2, 0.6, 0.9, 1.0]);
                Ok(())
            })
            .unwrap();
        app.sync_views();
        crate::distort_ui::menu(&mut app, &ctx, "edit.perspectiveWarp", &json!({})).unwrap().unwrap();
        let ev = |app: &mut PhotocraftApp, e| crate::distort_ui::pointer(app, e, egui::Modifiers::NONE);
        // Two planes sharing an edge (the second starts at the first one's corner and snaps).
        ev(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Move { x: 100.0, y: 100.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 100.0, y: 100.0 });
        ev(&mut app, ToolEvent::Down { x: 120.0, y: 30.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 180.0, y: 101.0 });
        // Drop its left corners next to the first plane's right corners: they snap.
        ev(&mut app, ToolEvent::Down { x: 120.0, y: 30.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 102.0, y: 21.0 });
        ev(&mut app, ToolEvent::Down { x: 120.0, y: 101.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 101.0, y: 99.0 });
        let s = app.distort.perspective.as_ref().unwrap();
        assert_eq!(s.planes.len(), 2);
        assert_eq!(s.planes[1].src[0], [100.0, 20.0], "snapped to the first plane's corner");
        assert_eq!(s.planes[1].src[3], [100.0, 100.0]);
        control(&mut app, &json!({"mode": "warp"})).unwrap();
        // Dragging the shared top corner moves both planes.
        ev(&mut app, ToolEvent::Down { x: 100.0, y: 20.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 100.0, y: 5.0 });
        let s = app.distort.perspective.as_ref().unwrap();
        assert_eq!(s.planes[0].dst[1], [100.0, 5.0]);
        assert_eq!(s.planes[1].dst[0], [100.0, 5.0]);
        assert_eq!(s.planes[0].src[1], [100.0, 20.0], "warp mode keeps the layout");
        let before = app.session.active().unwrap().history.past_len();
        commit(&mut app);
        assert_eq!(app.session.active().unwrap().history.past_len(), before + 1);
    }

    /// ⌘Z / ⌘⇧Z and Edit › Undo / Redo step the session's own edits (a plane drawn, a corner
    /// dragged, the mode switched), as in Photoshop; the document's history is left alone. The
    /// keys did nothing while the mode was open.
    #[test]
    fn undo_and_redo_step_the_sessions_own_edits() {
        let ctx = egui::Context::default();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.run("file.new", json!({"width": 200, "height": 120})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.run("edit.fill", json!({"contents": "color", "color": "#3366cc"})).unwrap();
        app.sync_views();
        let history = app.session.active().unwrap().history.past_len();
        crate::distort_ui::menu(&mut app, &ctx, "edit.perspectiveWarp", &json!({})).unwrap().unwrap();
        let ev = |app: &mut PhotocraftApp, e| crate::distort_ui::pointer(app, e, egui::Modifiers::NONE);
        let press = |app: &mut PhotocraftApp, modifiers: egui::Modifiers| {
            let events = [true, false].map(|pressed| egui::Event::Key { key: egui::Key::Z, physical_key: None, pressed, repeat: false, modifiers }).to_vec();
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| crate::shortcuts::handle(app, ui.ctx())).textures_delta.clear();
        };
        let planes = |app: &PhotocraftApp| app.distort.perspective.as_ref().unwrap().planes.clone();
        assert!(!crate::menus::is_enabled(&app, "edit.undo"), "nothing to undo yet");
        // Draw a plane, then drag its top-right corner (a press that moves nothing adds no step).
        ev(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Move { x: 100.0, y: 100.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 100.0, y: 100.0 });
        let drawn = planes(&app);
        ev(&mut app, ToolEvent::Down { x: 100.0, y: 20.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Move { x: 110.0, y: 10.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 120.0, y: 5.0 });
        ev(&mut app, ToolEvent::Down { x: 120.0, y: 5.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 120.0, y: 5.0 });
        let dragged = planes(&app);
        assert_eq!(dragged[0].src[1], [120.0, 5.0]);
        control(&mut app, &json!({"mode": "warp"})).unwrap();
        // ⌘Z: back to Layout, then the drag undone, then the plane gone.
        press(&mut app, egui::Modifiers::COMMAND);
        assert_eq!(app.distort.perspective.as_ref().unwrap().mode, PerspMode::Layout);
        press(&mut app, egui::Modifiers::COMMAND);
        assert_eq!(planes(&app), drawn, "the drag, not the click after it");
        assert!(crate::menus::is_enabled(&app, "edit.undo"));
        app.run("edit.undo", json!({})).unwrap();
        assert!(planes(&app).is_empty());
        assert!(!crate::menus::is_enabled(&app, "edit.undo") && crate::menus::is_enabled(&app, "edit.redo"));
        // ⌘⇧Z and Edit › Redo bring them back.
        press(&mut app, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
        assert_eq!(planes(&app), drawn);
        app.run("edit.redo", json!({})).unwrap();
        assert_eq!(planes(&app), dragged);
        // A new edit after an undo drops what was undone.
        press(&mut app, egui::Modifiers::COMMAND);
        control(&mut app, &json!({"planes": []})).unwrap();
        assert!(!crate::menus::is_enabled(&app, "edit.redo"));
        assert!(app.distort.perspective.is_some(), "the mode stays open");
        assert_eq!(app.session.active().unwrap().history.past_len(), history, "the document's history is untouched");
    }

    /// A plane drawn past the canvas edge of a zoomed-in image scrolls the view toward the
    /// pointer and keeps stretching into what scrolled in, as in Photoshop. The view stayed put, so
    /// a plane could not reach past what was on screen.
    #[test]
    fn a_plane_dragged_past_the_canvas_edge_scrolls_the_view() {
        use egui::{PointerButton, vec2};
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 200, "height": 150})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.run("edit.fill", json!({"contents": "color", "color": "#3366cc"})).unwrap();
        app.sync_views();
        app.ui.extras.snap = false;
        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 600.0)).build_ui_state(
            |ui, app: &mut PhotocraftApp| {
                let ctx = ui.ctx().clone();
                if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    return;
                }
                crate::shortcuts::handle(app, &ctx);
                egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
        h.run_steps(4);
        let v = &mut h.state_mut().ui.views[0];
        (v.zoom, v.center, v.fit_pending) = (8.0, [100.0, 75.0], false);
        h.run_steps(2);
        let ctx = h.ctx.clone();
        crate::distort_ui::menu(h.state_mut(), &ctx, "edit.perspectiveWarp", &json!({})).unwrap().unwrap();
        let screen = |h: &egui_kittest::Harness<'static, PhotocraftApp>, p: [f32; 2]| {
            let app = h.state();
            let v = &app.ui.views[0];
            let xf = ViewXform {
                rect: crate::rulers::content_rect(app, app.last_canvas_rect),
                zoom: v.zoom,
                center: v.center,
                flip: app.ui.view.flip_horizontal,
                rotation: v.rotation,
                aspect: app.ui.view.display_aspect(),
            };
            xf.to_screen(p[0], p[1])
        };
        let button = |h: &mut egui_kittest::Harness<'static, PhotocraftApp>, p: Pos2, pressed: bool| {
            h.event(egui::Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.run_steps(1);
        };
        let reach = |h: &egui_kittest::Harness<'static, PhotocraftApp>| match &h.state().distort.perspective.as_ref().unwrap().drag {
            Some(Drag::NewPlane { cur, .. }) => cur[1],
            _ => panic!("no plane being drawn"),
        };
        let p = screen(&h, [100.0, 75.0]);
        h.event(egui::Event::PointerMoved(p));
        h.run_steps(1);
        button(&mut h, p, true);
        let q = screen(&h, [105.0, 74.0]);
        h.event(egui::Event::PointerMoved(q));
        h.run_steps(1);
        let top = crate::rulers::content_rect(h.state(), h.state().last_canvas_rect).top();
        let past = egui::pos2(q.x, top - 20.0);
        h.event(egui::Event::PointerMoved(past));
        h.run_steps(1);
        let (center, before) = (h.state().ui.views[0].center[1], reach(&h));
        h.run_steps(10);
        assert!(h.state().ui.views[0].center[1] < center, "the view scrolled up toward the pointer");
        assert!(reach(&h) < before - 1.0, "the plane stretched into what scrolled in: {before} -> {}", reach(&h));
        button(&mut h, past, false);
        let s = h.state().distort.perspective.as_ref().unwrap();
        assert_eq!(s.planes.len(), 1);
        assert!(s.planes[0].src[0][1] < before - 1.0, "the plane reaches past what was on screen: {:?}", s.planes[0].src);
        let center = h.state().ui.views[0].center[1];
        h.run_steps(4);
        assert_eq!(h.state().ui.views[0].center[1], center, "released, the view stops");
    }

    #[test]
    fn replacing_the_planes_mid_corner_drag_ends_the_drag() {
        // #952: the drag kept (plane, corner) indices into the old list, so the next move or
        // release indexed the new, shorter one and panicked.
        for release in [false, true] {
            let ctx = egui::Context::default();
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
            app.session.execute("file.new", json!({"width": 100, "height": 80, "depth": 8})).unwrap();
            app.session.execute("layer.new.layer", json!({})).unwrap();
            app.session
                .edit("paint", |doc, active| {
                    doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(20, 30, 80, 50), &[1.0, 0.0, 0.0, 1.0]);
                    Ok(())
                })
                .unwrap();
            app.sync_views();
            crate::distort_ui::menu(&mut app, &ctx, "edit.perspectiveWarp", &json!({})).unwrap().unwrap();
            let ev = |app: &mut PhotocraftApp, e| crate::distort_ui::pointer(app, e, egui::Modifiers::NONE);
            ev(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 });
            ev(&mut app, ToolEvent::Move { x: 90.0, y: 70.0, pressure: 1.0 });
            ev(&mut app, ToolEvent::Up { x: 90.0, y: 70.0 });
            // Press a corner, then replace the planes while it's held.
            ev(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 });
            assert!(matches!(app.distort.perspective.as_ref().unwrap().drag, Some(Drag::Corner { .. })));
            control(&mut app, &json!({"planes": []})).unwrap();
            if release {
                ev(&mut app, ToolEvent::Up { x: 30.0, y: 30.0 });
            } else {
                ev(&mut app, ToolEvent::Move { x: 30.0, y: 30.0, pressure: 1.0 });
            }
            let s = app.distort.perspective.as_ref().unwrap();
            assert!(s.planes.is_empty() && s.drag.is_none(), "release {release}");
        }
    }

    /// Like Photoshop: double-clicking a smart object's Perspective Warp filter re-opens it in
    /// Warp mode with the recorded planes, and Commit edits that filter instead of stacking a
    /// second warp on the warped result.
    #[test]
    fn smart_filter_double_click_edits_the_recorded_warp() {
        let ctx = egui::Context::default();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.run("file.new", json!({"width": 120, "height": 100})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.run("edit.fill", json!({"contents": "color", "color": "#3366cc"})).unwrap();
        app.run("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        app.sync_views();
        let layer = app.session.active().unwrap().active_layer.unwrap();
        let first =
            json!([{"src": [[10.0, 10.0], [110.0, 10.0], [110.0, 90.0], [10.0, 90.0]], "dst": [[10.0, 10.0], [100.0, 20.0], [110.0, 90.0], [10.0, 90.0]]}]);
        app.run("edit.perspectiveWarp", json!({"planes": first})).unwrap();
        let filters = |app: &PhotocraftApp| match &app.session.active().unwrap().doc.layer(layer).unwrap().content {
            photocraft_doc::LayerContent::Smart(sm) => sm.smart_filters.clone(),
            _ => panic!("not a smart object"),
        };
        assert_eq!(filters(&app).len(), 1);
        // Other filters and layers are refused.
        assert!(open_smart_filter(&mut app, &ctx, layer, 3).is_err());
        assert!(app.distort.perspective.is_none());

        let sm = match &app.session.active().unwrap().doc.layer(layer).unwrap().content {
            photocraft_doc::LayerContent::Smart(sm) => sm.clone(),
            _ => panic!("not a smart object"),
        };
        crate::smart_ui::open_editor(&mut app, &ctx, layer.0, &sm, 0);
        let s = app.distort.perspective.as_ref().expect("the double-click re-opens Perspective Warp");
        assert_eq!(s.mode, PerspMode::Warp);
        assert_eq!(s.smart_filter, Some(0));
        assert_eq!(s.planes[0].dst[1], [100.0, 20.0], "the recorded warp");
        // Drag the warped corner further, then commit.
        let ev = |app: &mut PhotocraftApp, e| crate::distort_ui::pointer(app, e, egui::Modifiers::NONE);
        ev(&mut app, ToolEvent::Down { x: 100.0, y: 20.0, pressure: 1.0 });
        ev(&mut app, ToolEvent::Up { x: 90.0, y: 30.0 });
        let before = app.session.active().unwrap().history.past_len();
        commit(&mut app);
        assert!(app.distort.perspective.is_none());
        assert_eq!(app.session.active().unwrap().history.past_len(), before + 1);
        let f = filters(&app);
        assert_eq!(f.len(), 1, "the filter is edited, not stacked");
        assert_eq!(f[0].params["planes"][0]["dst"][1], json!([90.0, 30.0]));
        assert_eq!(f[0].params["planes"][0]["src"][1], json!([110.0, 10.0]), "the layout is kept");
    }

    /// Opacity changed in the Layers panel while Perspective Warp is open tints the preview at
    /// once, as in Free Transform (#1384), not only after Commit.
    #[test]
    fn preview_follows_layer_opacity_edits() {
        let ctx = egui::Context::default();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.run("file.new", json!({"width": 80, "height": 60})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.run("edit.fill", json!({"contents": "color", "color": "#ff0000"})).unwrap();
        app.sync_views();
        crate::distort_ui::menu(&mut app, &ctx, "edit.perspectiveWarp", &json!({})).unwrap().unwrap();
        let layer = app.distort.perspective.as_ref().unwrap().layer;
        assert_eq!(app.distort.perspective.as_ref().unwrap().opacity, 1.0);
        app.run("layer.setProps", json!({"layer": layer.0, "opacity": 0.4})).unwrap();
        let _ = crate::canvas::display_doc(&mut app, 0);
        let s = app.distort.perspective.as_ref().unwrap();
        assert!((s.opacity - 0.4).abs() < 1e-6, "{}", s.opacity);
        assert!(!s.preview_doc.layer(layer).unwrap().visible);
    }
}

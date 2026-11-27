//! Free Transform on a layer in a clipping group: the preview stays inside the clipping base and
//! keeps the layer's blend mode, as in Photoshop.
//!
//! The box normally draws the moving pixels as a texture over the document (Normal blending, no
//! clipping), which a clipped layer can't be drawn as: a mockup's full-canvas Multiply shadow
//! layer covered the whole canvas in black while the box was open, instead of staying on the
//! chair it is clipped to. So the whole clipping group is composited here instead, by the CPU
//! compositor, at the resolution it is shown at:
//!
//! - **below**: the base with the layers clipped under the moving one, rendered once per level;
//! - **moving**: the moving texels resampled through the box, clipped, with the layer's blend
//!   mode, opacity and (scaled) style;
//! - **above**: each layer clipped over the moving one, rendered once per level, clipped, with its
//!   blend mode.
//!
//! The group's layers are left out of the document under the box, and the composite is drawn in
//! their place (Normal blending: right for a Normal base, as a mockup's is). The pieces are
//! rendered per power-of-two level and kept; a frame only resamples the moving texels and
//! composites, within a pixel budget that drops the level while the pointer is down.

use std::sync::{Mutex, PoisonError};

use egui::{ColorImage, TextureHandle, TextureId, TextureOptions};
use photocraft_algo::transform::Homography;
use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_compose::Buffer;
use photocraft_doc::{Document, Layer, LayerContent, LayerId};
use photocraft_geom::{Rect, Size};

use super::preview::{show_only, solo_layers};
pub(crate) use super::still_mask::Frame as MeshFrame;
use crate::transform_tex::PreviewTextures;

/// Work pixels a composite may take while the pointer is down.
const DRAG_PIXELS: f64 = 1.5e6;
/// Work pixels a composite may take once the box rests.
const REST_PIXELS: f64 = 6.0e6;
/// Finest level kept per session (level 0 is full resolution).
const MAX_LEVEL: u32 = 8;

/// The clipping group a moving layer belongs to, in the document's own order (bottom to top).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Members {
    /// The base and the layers clipped between it and the moving one.
    pub below: Vec<LayerId>,
    pub moving: LayerId,
    /// The layers clipped over the moving one.
    pub above: Vec<LayerId>,
}

impl Members {
    /// Every layer of the group, the moving one included.
    #[cfg(test)]
    pub fn all(&self) -> Vec<LayerId> {
        self.below.iter().chain(std::iter::once(&self.moving)).chain(&self.above).copied().collect()
    }

    /// The group `id` is clipped in (at any depth), `None` when `id` isn't a clipped layer.
    pub fn of(layers: &[Layer], id: LayerId) -> Option<Self> {
        if let Some(i) = layers.iter().position(|l| l.id == id) {
            if !layers.get(i)?.clipped {
                return None;
            }
            let base = (0..i).rev().find(|&j| layers.get(j).is_some_and(|l| !l.clipped))?;
            let below = layers.get(base..i)?.iter().map(|l| l.id).collect();
            let above = layers.get(i + 1..)?.iter().take_while(|l| l.clipped).map(|l| l.id).collect();
            return Some(Self { below, moving: id, above });
        }
        layers.iter().find_map(|l| match &l.content {
            LayerContent::Group(g) => Self::of(&g.children, id),
            _ => None,
        })
    }
}

/// What a level's composite starts from: the group's area and its fixed layers, at that level.
pub(super) struct Pieces {
    level: u32,
    /// The group's area in work pixels (document pixels × 2^-level).
    rect: Rect,
    /// The work document: the below piece as the base, then a slot for the moving layer, then the
    /// above pieces, each clipped, with its blend mode.
    doc: Document,
}

struct Shown {
    key: Key,
    tex: TextureHandle,
    rect: [f32; 4],
}

#[derive(Clone, PartialEq)]
struct Key {
    revision: u64,
    display_key: u64,
    /// The box's quad, or a warp's mesh, hashed.
    shape: u64,
    level: u32,
    texel_level: u32,
    nearest: bool,
}

#[derive(Default)]
struct State {
    pieces: Vec<Pieces>,
    shown: Option<Shown>,
}

/// A clipped moving layer's preview: its whole clipping group, composited as the box has it.
pub(crate) struct ClipGroup {
    name: String,
    pub members: Members,
    /// The group's area on the canvas, in document pixels: where the base can show.
    area: Rect,
    /// The document the fixed pieces are rendered from, and its revision.
    source: Document,
    revision: u64,
    /// The moving layer as it is: blend mode, opacity, style.
    layer: Layer,
    /// The moving texels are flattened with the layer's style and opacity already (a smart object,
    /// type, a group): composite them as they are.
    rendered: bool,
    /// The texels lack the style (it is drawn again here, scaled to the level).
    styled: bool,
    state: Mutex<State>,
}

/// What one frame of the box composites.
pub(crate) struct Frame<'a> {
    pub texels: &'a PreviewTextures,
    pub quad: [[f64; 2]; 4],
    pub quad_scale: f32,
    pub nearest: bool,
    /// Screen pixels per document pixel.
    pub zoom: f32,
    pub dragging: bool,
    /// The moving layer's opacity as the box shows it.
    pub opacity: f32,
}

impl ClipGroup {
    /// The preview for moving layer `id` of `doc` (at `revision`), `None` unless it is clipped.
    /// `styled`: the texels are bare and the style is drawn again here.
    pub fn new(name: String, doc: &Document, revision: u64, id: LayerId, styled: bool) -> Option<Self> {
        let members = Members::of(&doc.layers, id)?;
        let layer = doc.layer(id)?.clone();
        let canvas = doc.bounds();
        let base = members.below.first().and_then(|b| doc.layer(*b))?;
        let area = photocraft_compose::composite_bounds(base, canvas).unwrap_or(canvas).intersect(&canvas);
        let rendered = !matches!(layer.content, LayerContent::Raster(_));
        Some(Self { name, members, area, source: doc.clone(), revision, layer, rendered, styled, state: Mutex::new(State::default()) })
    }

    /// Follow an edit made while the box is open: the fixed pieces are rendered again.
    pub fn rebuild(&mut self, doc: &Document, revision: u64) {
        if let Some(fresh) = Self::new(self.name.clone(), doc, revision, self.members.moving, self.styled) {
            *self = fresh;
        }
    }

    /// The level a frame composites at: the finest one no finer than the screen, within budget.
    fn level(&self, zoom: f32, dragging: bool) -> u32 {
        let budget = if dragging { DRAG_PIXELS } else { REST_PIXELS };
        let area = f64::from(self.area.width()) * f64::from(self.area.height());
        let mut level = 0;
        let zoom = if zoom.is_finite() && zoom > 0.0 { f64::from(zoom) } else { 1.0 };
        while level < MAX_LEVEL {
            let s = scale(level);
            if s / 2.0 >= zoom.min(1.0) || area * s * s > budget {
                level += 1;
            } else {
                break;
            }
        }
        level
    }

    /// The fixed pieces at `level`.
    pub(super) fn pieces(&self, level: u32) -> Option<Pieces> {
        let s = scale(level);
        let rect = work_rect(self.area, s);
        let (w, h) = (rect.width(), rect.height());
        if w == 0 || h == 0 {
            return None;
        }
        let canvas = Size::new(((f64::from(self.source.size.width) * s).ceil() as u32).max(1), ((f64::from(self.source.size.height) * s).ceil() as u32).max(1));
        let mut doc = Document::new("clip-group", canvas, ColorMode::Rgb, SampleType::F32);
        doc.global_light = self.source.global_light;
        doc.patterns = self.source.patterns.clone();
        // The base with what is clipped under the moving layer, as it composites now.
        let mut below = self.source.clone();
        show_only(&mut below.layers, &self.members.below);
        let mut base = raster_layer("below", rect, &photocraft_compose::render_reduced_rect(&below, self.area, w, h));
        base.clipped = false;
        doc.layers.push(base);
        // The slot the moving layer takes each frame.
        doc.layers.push(Layer::raster("moving", PixelFormat::RGBA32F));
        for &id in &self.members.above {
            let Some(l) = self.source.layer(id).filter(|l| l.visible) else { continue };
            let mut solo = self.source.clone();
            solo_layers(&mut solo.layers, &[id]);
            if let Some(s) = solo.layer_mut(id) {
                // Rendered on its own over nothing: the mode applies here, against the group.
                s.blend = BlendMode::Normal;
            }
            let mut piece = raster_layer("above", rect, &photocraft_compose::render_reduced_rect(&solo, self.area, w, h));
            piece.clipped = true;
            piece.blend = l.blend;
            doc.layers.push(piece);
        }
        Some(Pieces { level, rect, doc })
    }

    /// The group composited with the moving texels (`image`, premultiplied, `uv` covering the
    /// box's source rectangle) on `quad`, at `level`, and the document rectangle it covers.
    pub(super) fn compose(&self, pieces: &Pieces, image: &ColorImage, uv: [f32; 2], frame: &Frame) -> Option<(Buffer, [f32; 4])> {
        let s = scale(pieces.level);
        let to_quad = Homography::rect_to_quad([0.0, 0.0, 1.0, 1.0], frame.quad.map(|q| [q[0] * s, q[1] * s]))?;
        let to_unit = to_quad.inverse()?;
        let inside = frame.quad.iter().fold([0.0; 2], |c, q| [c[0] + q[0] * s / 4.0, c[1] + q[1] * s / 4.0]);
        let moving = crate::transform_fx::resample(image, uv, &to_unit, inside, pieces.rect, frame.nearest);
        self.compose_moving(pieces, moving, frame.opacity)
    }

    /// The group composited with a warp's mesh of the moving texels (`image`, premultiplied, `uv`
    /// covering the box's source rectangle), at `level`.
    fn compose_mesh(&self, pieces: &Pieces, image: &ColorImage, uv: [f32; 2], mesh: &MeshFrame) -> Option<(Buffer, [f32; 4])> {
        let s = scale(pieces.level);
        let drawn = super::still_mask::rasterize(image, uv, mesh, s, pieces.rect, |_, _| 1.0);
        let mut moving = Buffer::transparent(pieces.rect);
        if drawn.len() != moving.px.len() {
            return None;
        }
        // Premultiplied 0..255, as drawn, to the straight-alpha floats the compositor takes.
        for (o, p) in moving.px.iter_mut().zip(&drawn) {
            let a = p[3] / 255.0;
            if a > 0.0 {
                *o = [p[0] / 255.0 / a, p[1] / 255.0 / a, p[2] / 255.0 / a, a.min(1.0)].map(|v| v.clamp(0.0, 1.0));
            }
        }
        self.compose_moving(pieces, moving, mesh.opacity)
    }

    /// The group composited with `moving` (straight-alpha floats over the work rectangle) in the
    /// moving layer's slot, and the document rectangle it covers.
    fn compose_moving(&self, pieces: &Pieces, moving: Buffer, opacity: f32) -> Option<(Buffer, [f32; 4])> {
        let s = scale(pieces.level);
        let mut doc = pieces.doc.clone();
        let mut l = if self.styled { crate::transform_fx::work_layer(&self.layer, s) } else { Layer::raster("moving", PixelFormat::RGBA32F) };
        l.content = LayerContent::Raster(surface(&moving));
        l.clipped = true;
        l.visible = true;
        l.blend = self.layer.blend;
        if !self.styled {
            // Raw pixels take the layer's opacity here; flattened texels carry it already.
            l.opacity = if self.rendered { 1.0 } else { opacity.clamp(0.0, 1.0) };
            l.fill_opacity = 1.0;
        }
        *doc.layers.get_mut(1)? = l;
        let out = photocraft_compose::render(&doc, pieces.rect);
        let r = pieces.rect;
        let doc_rect = [r.x0 as f32 / s as f32, r.y0 as f32 / s as f32, r.x1 as f32 / s as f32, r.y1 as f32 / s as f32];
        Some((out, doc_rect))
    }

    /// The composite for `frame` and the document rectangle it covers, made again only when the
    /// box, the level or the document changed.
    pub fn texture(
        &self,
        ctx: &egui::Context,
        frame: &Frame,
        display: Option<&photocraft_engine::display_color::CanvasDisplay>,
    ) -> Option<(TextureId, [f32; 4])> {
        let level = self.level(frame.zoom, frame.dragging);
        let texel_level = PreviewTextures::choose(scale(level) as f32, frame.quad_scale, frame.nearest).0;
        let q = frame.quad.map(|q| q.map(f64::to_bits));
        let shape = hash_of(&[q[0][0], q[0][1], q[1][0], q[1][1], q[2][0], q[2][1], q[3][0], q[3][1]]);
        self.shown(
            ctx,
            Key { revision: self.revision, display_key: display.map_or(0, |d| d.key), shape, level, texel_level, nearest: frame.nearest },
            frame.texels,
            display,
            |pieces, image, uv| self.compose(pieces, image, uv, frame),
        )
    }

    /// The composite for a Warp frame (its mesh drawn by the CPU, still_mask.rs's [`MeshFrame`])
    /// and the document rectangle it covers: a clipped layer's Warp preview stays inside its base
    /// too, as its Free Transform preview does.
    pub fn mesh_texture(
        &self,
        ctx: &egui::Context,
        mesh: &MeshFrame,
        display: Option<&photocraft_engine::display_color::CanvasDisplay>,
    ) -> Option<(TextureId, [f32; 4])> {
        let level = self.level(mesh.zoom, mesh.dragging);
        let texel_level = PreviewTextures::choose(scale(level) as f32, mesh.quad_scale, mesh.nearest).0;
        let mut bits: Vec<u64> = mesh.pos.iter().chain(mesh.uv).flat_map(|p| [u64::from(p[0].to_bits()), u64::from(p[1].to_bits())]).collect();
        bits.extend(mesh.indices.iter().map(|&i| u64::from(i)));
        bits.push(u64::from(mesh.opacity.to_bits()));
        let key = Key { revision: self.revision, display_key: display.map_or(0, |d| d.key), shape: hash_of(&bits), level, texel_level, nearest: mesh.nearest };
        self.shown(ctx, key, mesh.texels, display, |pieces, image, uv| self.compose_mesh(pieces, image, uv, mesh))
    }

    /// The texture for `key`, composited again by `compose` only when the key changed.
    fn shown(
        &self,
        ctx: &egui::Context,
        key: Key,
        texels: &PreviewTextures,
        display: Option<&photocraft_engine::display_color::CanvasDisplay>,
        compose: impl FnOnce(&Pieces, &ColorImage, [f32; 2]) -> Option<(Buffer, [f32; 4])>,
    ) -> Option<(TextureId, [f32; 4])> {
        let (level, texel_level) = (key.level, key.texel_level);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = state.shown.as_ref().filter(|s| s.key == key) {
            return Some((s.tex.id(), s.rect));
        }
        if !state.pieces.iter().any(|p| p.level == level) {
            let p = self.pieces(level)?;
            // The level in use and the one it last changed from: a drag and its rest.
            if state.pieces.len() >= 2 {
                state.pieces.remove(0);
            }
            state.pieces.push(p);
        }
        let pieces = state.pieces.iter().find(|p| p.level == level)?;
        let (image, uv) = texels.level_image(texel_level)?;
        let (out, rect) = compose(pieces, &image, uv)?;
        let tex = ctx.load_texture(self.name.clone(), crate::canvas::display_image(display, &out), TextureOptions::LINEAR);
        let id = tex.id();
        state.shown = Some(Shown { key, tex, rect });
        Some((id, rect))
    }
}

/// A hash of `values` (a frame's shape, for its key).
fn hash_of(values: &[u64]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    values.hash(&mut h);
    h.finish()
}

/// Work pixels per document pixel at `level`.
fn scale(level: u32) -> f64 {
    0.5f64.powi(level.min(30) as i32)
}

/// `area` (document pixels) at scale `s`, grown to whole work pixels.
fn work_rect(area: Rect, s: f64) -> Rect {
    let lo = |v: i32| (f64::from(v) * s).floor() as i32;
    let hi = |v: i32| (f64::from(v) * s).ceil() as i32;
    Rect::new(lo(area.x0), lo(area.y0), hi(area.x1), hi(area.y1))
}

/// `buf`'s pixels (straight alpha), whatever rectangle it reports, as a surface over `rect`.
fn raster_layer(name: &str, rect: Rect, buf: &Buffer) -> Layer {
    let mut l = Layer::raster(name, PixelFormat::RGBA32F);
    let placed = Buffer { rect, px: buf.px.clone() };
    l.content = LayerContent::Raster(surface(&placed));
    l
}

/// `buf` (straight-alpha floats over its rect) as an RGBA32F surface.
fn surface(buf: &Buffer) -> photocraft_raster::Surface {
    let mut s = photocraft_raster::Surface::new(PixelFormat::RGBA32F);
    let n = buf.rect.width() as usize * buf.rect.height() as usize;
    if buf.px.len() == n && n > 0 {
        let flat: Vec<f32> = buf.px.iter().flatten().copied().collect();
        s.write_region(buf.rect, &flat);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;

    fn doc() -> Document {
        Document::new("t", Size::new(100, 100), ColorMode::Rgb, SampleType::U8)
    }

    /// A raster layer filled with `rgba` over `r`.
    fn filled(name: &str, r: Rect, rgba: [f32; 4]) -> Layer {
        let mut l = Layer::raster(name, PixelFormat::RGBA8);
        if let LayerContent::Raster(s) = &mut l.content {
            let px: Vec<f32> = (0..r.width() * r.height()).flat_map(|_| rgba).collect();
            s.write_region(r, &px);
        }
        l
    }

    /// A white base over the middle, a full-canvas 50 % grey Multiply layer clipped to it (the
    /// moving one), and a layer clipped over that.
    fn mockup() -> (Document, LayerId) {
        let mut d = doc();
        let base = filled("base", Rect::new(30, 30, 70, 70), [1.0, 1.0, 1.0, 1.0]);
        let mut shadow = filled("shadow", Rect::new(0, 0, 100, 100), [0.5, 0.5, 0.5, 1.0]);
        shadow.clipped = true;
        shadow.blend = BlendMode::Multiply;
        let mut top = filled("top", Rect::new(0, 0, 100, 100), [1.0, 1.0, 1.0, 0.0]);
        top.clipped = true;
        let id = shadow.id;
        d.layers = vec![base, shadow, top].into();
        (d, id)
    }

    #[test]
    fn the_group_of_a_clipped_layer_is_found_at_any_depth() {
        let (d, id) = mockup();
        let m = Members::of(&d.layers, id).unwrap();
        assert_eq!(m.below, vec![d.layers[0].id]);
        assert_eq!(m.above, vec![d.layers[2].id]);
        assert_eq!(m.all().len(), 3);
        assert!(Members::of(&d.layers, d.layers[0].id).is_none(), "a base is not clipped");
        // Inside a group.
        let mut outer = doc();
        outer.layers = vec![Layer::group("g", d.layers.to_vec())].into();
        assert_eq!(Members::of(&outer.layers, id).map(|m| m.moving), Some(id));
    }

    #[test]
    fn the_moving_layer_stays_inside_its_base_with_its_blend_mode() {
        let (d, id) = mockup();
        let cg = ClipGroup::new("t".into(), &d, 1, id, false).unwrap();
        let pieces = cg.pieces(0).unwrap();
        // The moving texels: the full-canvas grey, unmoved.
        let image = ColorImage::new([100, 100], vec![Color32::from_gray(128); 100 * 100]);
        let frame_quad = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let texels = PreviewTextures::new(&egui::Context::default(), "t".into(), image.clone(), [1.0, 1.0]);
        let frame = Frame { texels: &texels, quad: frame_quad, quad_scale: 1.0, nearest: false, zoom: 1.0, dragging: false, opacity: 1.0 };
        let (out, rect) = cg.compose(&pieces, &image, [1.0, 1.0], &frame).unwrap();
        assert_eq!(rect, [30.0, 30.0, 70.0, 70.0], "the composite covers the base, not the canvas");
        let inside = out.get(50, 50);
        assert!((inside[0] - 0.5).abs() < 0.03 && inside[3] > 0.99, "white × 50 % grey multiplied: {inside:?}");
        assert!(!out.rect.contains(10, 10), "nothing of the moving layer outside the base");
        assert_eq!(cg.members.all().len(), 3);
    }

    #[test]
    fn a_warps_mesh_stays_inside_the_base_with_its_blend_mode() {
        let (d, id) = mockup();
        let cg = ClipGroup::new("t".into(), &d, 1, id, false).unwrap();
        let pieces = cg.pieces(0).unwrap();
        // The moving texels, the full-canvas grey, drawn by a mesh over the whole canvas.
        let image = ColorImage::new([100, 100], vec![Color32::from_gray(128); 100 * 100]);
        let texels = PreviewTextures::new(&egui::Context::default(), "t".into(), image.clone(), [1.0, 1.0]);
        let pos = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
        let uv = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let mesh = MeshFrame {
            texels: &texels,
            pos: &pos,
            uv: &uv,
            indices: &[0, 1, 2, 0, 2, 3],
            opacity: 1.0,
            quad_scale: 1.0,
            nearest: false,
            zoom: 1.0,
            dragging: false,
        };
        let (out, rect) = cg.compose_mesh(&pieces, &image, [1.0, 1.0], &mesh).unwrap();
        assert_eq!(rect, [30.0, 30.0, 70.0, 70.0], "the composite covers the base, not the canvas");
        let inside = out.get(50, 50);
        assert!((inside[0] - 0.5).abs() < 0.03 && inside[3] > 0.99, "white × 50 % grey multiplied: {inside:?}");
        assert!(!out.rect.contains(10, 10), "nothing of the moving layer outside the base");
    }

    #[test]
    fn a_large_group_drops_a_level_while_dragging() {
        let (d, id) = mockup();
        let mut cg = ClipGroup::new("t".into(), &d, 1, id, false).unwrap();
        assert_eq!(cg.level(1.0, true), 0, "a small group composites at full size");
        assert_eq!(cg.level(0.25, false), 2, "never finer than the screen");
        cg.area = Rect::new(0, 0, 4000, 4000);
        assert!(cg.level(1.0, true) >= 2, "16 MP drops to within the drag budget");
        assert!(cg.level(1.0, true) > cg.level(1.0, false));
    }
}

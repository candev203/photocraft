//! Free Transform and Warp on a layer whose mask is not linked to it, or inside a group with a
//! mask: the pixels move and the mask stays where it is, as in Photoshop (and as the commit leaves
//! them). A group's mask never moves with one of its layers.
//!
//! The box normally draws the moving pixels as a textured mesh over the document, with any linked
//! mask already in the texels. An unlinked mask can't ride along in them: it has to cut the moved
//! pixels where it is on the canvas. So the mesh (the box's quad grid, or the warp's) is drawn
//! here by the CPU instead, into the area the mask lets anything through, at the resolution it is
//! shown at, and each pixel is scaled by the mask's value there. The mask is read once per
//! session; a frame only resamples the texels through the mesh, within a pixel budget that drops
//! the level while the pointer is down.

use std::hash::{Hash, Hasher};
use std::sync::{Mutex, PoisonError};

use egui::{Color32, ColorImage, TextureHandle, TextureId, TextureOptions};
use photocraft_doc::{Document, Layer, LayerId};
use photocraft_geom::Rect;

use crate::transform_tex::PreviewTextures;

/// Work pixels a frame may take while the pointer is down, and once the box rests.
const DRAG_PIXELS: f64 = 1.5e6;
const REST_PIXELS: f64 = 6.0e6;
/// Coarsest level (level 0 is full resolution).
const MAX_LEVEL: u32 = 8;
/// Mask values at or below this hide the pixels.
const HIDDEN: u8 = 0;

/// A moving layer's unlinked masks, as values over the canvas area they let anything through.
pub(crate) struct StillMask {
    name: String,
    /// Where the mask is above zero (document pixels), and its values there, row by row (0..=255).
    area: Rect,
    values: Vec<u8>,
    shown: Mutex<Option<Shown>>,
}

struct Shown {
    key: u64,
    tex: TextureHandle,
    rect: [f32; 4],
}

/// What one frame draws: the box's mesh in document space with uvs over the texels (0..1 of the
/// part `texels` covers), its triangles, and the layer's opacity.
pub(crate) struct Frame<'a> {
    pub texels: &'a PreviewTextures,
    pub pos: &'a [[f32; 2]],
    pub uv: &'a [[f32; 2]],
    pub indices: &'a [u32],
    pub opacity: f32,
    pub quad_scale: f32,
    pub nearest: bool,
    /// Screen pixels per document pixel.
    pub zoom: f32,
    pub dragging: bool,
}

/// `l` with only its enabled masks that don't move with it (`None` when every enabled mask is
/// linked, or there is none).
pub(crate) fn unlinked_only(l: &Layer) -> Option<Layer> {
    let pixel = l.mask.as_ref().is_some_and(|m| m.enabled && !m.linked);
    let vector = l.vector_mask.as_ref().is_some_and(|v| v.enabled && !v.linked);
    if !pixel && !vector {
        return None;
    }
    let mut out = l.clone();
    if let Some(m) = out.mask.as_mut().filter(|m| m.linked) {
        m.enabled = false;
    }
    if let Some(v) = out.vector_mask.as_mut().filter(|v| v.linked) {
        v.enabled = false;
    }
    Some(out)
}

/// Turn off `id`'s unlinked masks in `doc`, and the masks of the groups holding it: a render of
/// the layer then has only the masks that move with it. Left on, a group's mask was baked into
/// the moving texels and dragged along with the layer until the transform was committed.
pub(crate) fn drop_unlinked(doc: &mut Document, id: LayerId) {
    if let Some(l) = doc.layer_mut(id) {
        if let Some(m) = l.mask.as_mut().filter(|m| !m.linked) {
            m.enabled = false;
        }
        if let Some(v) = l.vector_mask.as_mut().filter(|v| !v.linked) {
            v.enabled = false;
        }
    }
    let groups: Vec<LayerId> = ancestors(&doc.layers, id).iter().map(|g| g.id).collect();
    for g in groups {
        if let Some(l) = doc.layer_mut(g) {
            if let Some(m) = l.mask.as_mut() {
                m.enabled = false;
            }
            if let Some(v) = l.vector_mask.as_mut() {
                v.enabled = false;
            }
        }
    }
}

/// Deepest group nesting followed: a document deeper than this is treated as having no more
/// groups around the layer.
const MAX_DEPTH: usize = 256;

/// The groups holding layer `id`, outermost first (empty when it is at the top level or absent).
pub(crate) fn ancestors(layers: &[Layer], id: LayerId) -> Vec<&Layer> {
    fn walk<'a>(layers: &'a [Layer], id: LayerId, depth: usize, path: &mut Vec<&'a Layer>) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        for l in layers {
            if l.id == id {
                return true;
            }
            if let photocraft_doc::LayerContent::Group(g) = &l.content {
                path.push(l);
                if walk(&g.children, id, depth + 1, path) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let mut path = Vec::new();
    if walk(layers, id, 0, &mut path) { path } else { Vec::new() }
}

/// `l` with only its enabled masks (`None` when it has none enabled): a group's masks, which stay
/// where they are when a layer in it moves.
fn enabled_masks(l: &Layer) -> Option<Layer> {
    let pixel = l.mask.as_ref().is_some_and(|m| m.enabled);
    let vector = l.vector_mask.as_ref().is_some_and(|v| v.enabled);
    (pixel || vector).then(|| l.clone())
}

/// The value (0..=1) of `l`'s enabled masks at every pixel of `canvas`, row by row.
fn mask_values(l: &Layer, canvas: Rect) -> Option<Vec<f32>> {
    Some(match photocraft_compose::masks::combined_mask(l, canvas) {
        Some(s) => {
            let ch = s.channels().max(1);
            s.read_region(canvas).chunks_exact(ch).map(|c| c.first().copied().unwrap_or(1.0)).collect()
        }
        None => {
            let m = l.mask.as_ref().filter(|m| m.enabled)?;
            let ch = m.surface.channels().max(1);
            m.surface.read_region(canvas).chunks_exact(ch).map(|c| 1.0 - m.density * (1.0 - c.first().copied().unwrap_or(1.0))).collect()
        }
    })
}

impl StillMask {
    /// The masks that stay put while layer `id` in `doc` moves: its unlinked ones and those of
    /// the groups holding it, multiplied. `None` when there are none enabled.
    pub fn new(name: String, doc: &Document, id: LayerId) -> Option<Self> {
        let canvas = doc.bounds();
        let (w, h) = (canvas.width() as usize, canvas.height() as usize);
        let own = unlinked_only(doc.layer(id)?);
        let groups = ancestors(&doc.layers, id).into_iter().filter_map(enabled_masks);
        let mut values: Option<Vec<f32>> = None;
        for l in own.into_iter().chain(groups) {
            let Some(v) = mask_values(&l, canvas).filter(|v| v.len() >= w.saturating_mul(h)) else { continue };
            values = Some(match values {
                None => v,
                Some(acc) => acc.iter().zip(&v).map(|(a, b)| a * b).collect(),
            });
        }
        let values = values?;
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        // The bounds of what shows, and the values there.
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for (y, row) in values.chunks_exact(w.max(1)).enumerate() {
            if let Some(first) = row.iter().position(|v| byte(*v) > HIDDEN) {
                let last = row.iter().rposition(|v| byte(*v) > HIDDEN).unwrap_or(first);
                (x0, x1, y0, y1) = (x0.min(first), x1.max(last + 1), y0.min(y), y1.max(y + 1));
            }
        }
        if x0 >= x1 || y0 >= y1 {
            return Some(Self { name, area: Rect::EMPTY, values: Vec::new(), shown: Mutex::new(None) });
        }
        let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            out.extend(values.get(y * w + x0..y * w + x1).unwrap_or(&[]).iter().map(|v| byte(*v)));
        }
        let area = Rect::new(canvas.x0 + x0 as i32, canvas.y0 + y0 as i32, canvas.x0 + x1 as i32, canvas.y0 + y1 as i32);
        Some(Self { name, area, values: out, shown: Mutex::new(None) })
    }

    /// The mask's value (0..=1) at document pixel (`x`, `y`).
    fn at(&self, x: i32, y: i32) -> f32 {
        if !self.area.contains(x, y) {
            return 0.0;
        }
        let i = (y - self.area.y0) as usize * self.area.width() as usize + (x - self.area.x0) as usize;
        f32::from(self.values.get(i).copied().unwrap_or(0)) / 255.0
    }

    /// The level a frame draws at: the finest one no finer than the screen, within budget.
    fn level(&self, zoom: f32, dragging: bool) -> u32 {
        let budget = if dragging { DRAG_PIXELS } else { REST_PIXELS };
        let area = f64::from(self.area.width()) * f64::from(self.area.height());
        let zoom = if zoom.is_finite() && zoom > 0.0 { f64::from(zoom) } else { 1.0 };
        let mut level = 0;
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

    /// The moved pixels cut by the mask, and the document rectangle they cover; made again only
    /// when the mesh, the level or the display changed. `None` when nothing shows.
    pub fn texture(&self, ctx: &egui::Context, frame: &Frame, display: Option<&photocraft_engine::display_color::CanvasDisplay>) -> Option<(TextureId, [f32; 4])> {
        if self.area.is_empty() {
            return None;
        }
        let level = self.level(frame.zoom, frame.dragging);
        let s = scale(level);
        let texel_level = PreviewTextures::choose(s as f32, frame.quad_scale, frame.nearest).0;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for p in frame.pos.iter().chain(frame.uv) {
            p[0].to_bits().hash(&mut hasher);
            p[1].to_bits().hash(&mut hasher);
        }
        (frame.indices, level, texel_level, frame.nearest, frame.opacity.to_bits(), display.map_or(0, |d| d.key)).hash(&mut hasher);
        let key = hasher.finish();
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sh) = shown.as_ref().filter(|sh| sh.key == key) {
            return Some((sh.tex.id(), sh.rect));
        }
        let (image, uv) = frame.texels.level_image(texel_level)?;
        let rect = work_rect(self.area, s);
        let out = self.draw(&image, uv, frame, s, rect);
        let out = match display.filter(|d| !d.is_identity()) {
            Some(d) => crate::transform_tex::display_image(&out, d),
            None => out,
        };
        let opts = if frame.nearest { TextureOptions::NEAREST } else { TextureOptions::LINEAR };
        let tex = ctx.load_texture(self.name.clone(), out, opts);
        let r = [rect.x0 as f32 / s as f32, rect.y0 as f32 / s as f32, rect.x1 as f32 / s as f32, rect.y1 as f32 / s as f32];
        let id = tex.id();
        *shown = Some(Shown { key, tex, rect: r });
        Some((id, r))
    }

    /// The mesh's triangles drawn over `rect` (work pixels, document × `s`), texels sampled
    /// bilinearly (or nearest), later triangles over earlier ones, each pixel scaled by the mask.
    fn draw(&self, image: &ColorImage, uv: [f32; 2], frame: &Frame, s: f64, rect: Rect) -> ColorImage {
        let opacity = frame.opacity.clamp(0.0, 1.0);
        let px = rasterize(image, uv, frame, s, rect, |x, y| self.at(x, y) * opacity);
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        let pixels = px.iter().map(|p| {
            let c = p.map(|v| v.round().clamp(0.0, 255.0) as u8);
            Color32::from_rgba_premultiplied(c[0], c[1], c[2], c[3])
        });
        ColorImage::new([w.max(1), h.max(1)], if w * h == 0 { vec![Color32::TRANSPARENT] } else { pixels.collect() })
    }
}

/// `frame`'s mesh drawn by the CPU over `rect` (work pixels, document × `s`), row by row:
/// premultiplied 0..255 values, texels sampled bilinearly (or nearest), later triangles over
/// earlier ones, each pixel scaled by `weight` at its document pixel (nothing drawn at 0). The
/// Warp preview of a layer with an unlinked mask uses it (the mask's values), and that of a
/// clipped layer (clip_group.rs, all ones).
pub(super) fn rasterize(image: &ColorImage, uv: [f32; 2], frame: &Frame, s: f64, rect: Rect, weight: impl Fn(i32, i32) -> f32) -> Vec<[f32; 4]> {
    let (w, h) = (rect.width() as usize, rect.height() as usize);
    let mut px = vec![[0.0f32; 4]; w * h];
    let [tw, th] = image.size;
    if tw == 0 || th == 0 {
        return px;
    }
    let texel = |x: i64, y: i64| -> [f32; 4] {
        let (x, y) = (x.clamp(0, tw as i64 - 1) as usize, y.clamp(0, th as i64 - 1) as usize);
        image.pixels.get(y * tw + x).map_or([0.0; 4], |c| c.to_array().map(f32::from))
    };
    let sample = |u: f32, v: f32| -> [f32; 4] {
        let (fx, fy) = (u * uv[0] * tw as f32 - 0.5, v * uv[1] * th as f32 - 0.5);
        if frame.nearest {
            return texel((fx + 0.5).floor() as i64, (fy + 0.5).floor() as i64);
        }
        let (x0, y0) = (fx.floor(), fy.floor());
        let (ax, ay) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1), texel(x0 + 1, y0 + 1));
        std::array::from_fn(|k| (a[k] * (1.0 - ax) + b[k] * ax) * (1.0 - ay) + (c[k] * (1.0 - ax) + d[k] * ax) * ay)
    };
    let at = |i: u32| -> Option<([f64; 2], [f32; 2])> {
        let p = frame.pos.get(i as usize)?;
        let t = frame.uv.get(i as usize)?;
        Some(([f64::from(p[0]) * s - f64::from(rect.x0), f64::from(p[1]) * s - f64::from(rect.y0)], *t))
    };
    for tri in frame.indices.as_chunks::<3>().0 {
        let (Some(a), Some(b), Some(c)) = (at(tri[0]), at(tri[1]), at(tri[2])) else { continue };
        let area = (b.0[0] - a.0[0]) * (c.0[1] - a.0[1]) - (b.0[1] - a.0[1]) * (c.0[0] - a.0[0]);
        if !area.is_finite() || area.abs() < 1e-12 {
            continue;
        }
        let lo = |k: usize| a.0[k].min(b.0[k]).min(c.0[k]).floor().max(0.0);
        let hi = |k: usize, n: usize| a.0[k].max(b.0[k]).max(c.0[k]).ceil().min(n as f64);
        let (x0, x1, y0, y1) = (lo(0) as usize, hi(0, w) as usize, lo(1) as usize, hi(1, h) as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let (qx, qy) = (x as f64 + 0.5, y as f64 + 0.5);
                // Barycentric weights; inside when all have the triangle's sign (edges in).
                let w0 = ((b.0[0] - qx) * (c.0[1] - qy) - (b.0[1] - qy) * (c.0[0] - qx)) / area;
                let w1 = ((c.0[0] - qx) * (a.0[1] - qy) - (c.0[1] - qy) * (a.0[0] - qx)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-9 || w1 < -1e-9 || w2 < -1e-9 {
                    continue;
                }
                let doc = ((rect.x0 as f64 + qx) / s, (rect.y0 as f64 + qy) / s);
                let m = weight(doc.0.floor() as i32, doc.1.floor() as i32);
                if m <= 0.0 {
                    continue;
                }
                let (w0, w1, w2) = (w0 as f32, w1 as f32, w2 as f32);
                let src = sample(a.1[0] * w0 + b.1[0] * w1 + c.1[0] * w2, a.1[1] * w0 + b.1[1] * w1 + c.1[1] * w2).map(|v| v * m);
                let Some(dst) = px.get_mut(y * w + x) else { continue };
                let keep = 1.0 - src[3] / 255.0;
                *dst = std::array::from_fn(|k| src[k] + dst[k] * keep);
            }
        }
    }
    px
}

/// Work pixels per document pixel at `level`.
fn scale(level: u32) -> f64 {
    0.5f64.powi(level.min(30) as i32)
}

/// `area` (document pixels) in work pixels at scale `s`, grown to whole pixels.
fn work_rect(area: Rect, s: f64) -> Rect {
    let f = |v: i32, up: bool| {
        let x = f64::from(v) * s;
        (if up { x.ceil() } else { x.floor() }) as i32
    };
    Rect::new(f(area.x0, false), f(area.y0, false), f(area.x1, true), f(area.y1, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::PixelFormat;
    use photocraft_doc::{Document, Layer, LayerMask};
    use photocraft_geom::Size;

    fn doc_with_mask(linked: bool) -> (Document, LayerId) {
        let mut doc = Document::new("t", Size::new(40, 40), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
        let mut l = Layer::raster("moving", PixelFormat::RGBA8);
        // A mask that shows only x in 10..20.
        let mut mask = LayerMask::hide_all();
        mask.surface.write_region(Rect::new(10, 0, 20, 40), &vec![1.0; 10 * 40]);
        mask.linked = linked;
        l.mask = Some(mask);
        let id = l.id;
        doc.layers.push(l);
        (doc, id)
    }

    #[test]
    fn only_unlinked_masks_stay_behind() {
        let (doc, id) = doc_with_mask(true);
        assert!(StillMask::new("t".into(), &doc, id).is_none(), "a linked mask moves with the pixels");
        let (doc, id) = doc_with_mask(false);
        let m = StillMask::new("t".into(), &doc, id).unwrap();
        assert_eq!(m.area, Rect::new(10, 0, 20, 40));
        assert_eq!((m.at(9, 5), m.at(10, 5), m.at(19, 39), m.at(20, 5)), (0.0, 1.0, 1.0, 0.0));
        let mut solo = doc.clone();
        drop_unlinked(&mut solo, id);
        assert!(solo.layer(id).unwrap().mask.as_ref().is_some_and(|m| !m.enabled));
    }

    /// A layer (with no mask) in a group whose mask shows only x in 10..20.
    fn doc_in_masked_group() -> (Document, LayerId, LayerId) {
        let mut doc = Document::new("t", Size::new(40, 40), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
        let l = Layer::raster("moving", PixelFormat::RGBA8);
        let id = l.id;
        let mut g = Layer::group("Group 1", vec![l]);
        let mut mask = LayerMask::hide_all();
        mask.surface.write_region(Rect::new(10, 0, 20, 40), &vec![1.0; 10 * 40]);
        // Linked to the group: still not moved by a transform of one of its layers.
        mask.linked = true;
        g.mask = Some(mask);
        let gid = g.id;
        doc.layers.push(g);
        (doc, id, gid)
    }

    #[test]
    fn a_groups_mask_stays_put_while_a_layer_in_it_moves() {
        let (doc, id, gid) = doc_in_masked_group();
        let m = StillMask::new("t".into(), &doc, id).expect("the group's mask cuts the moving pixels where it is");
        assert_eq!(m.area, Rect::new(10, 0, 20, 40));
        assert_eq!((m.at(9, 5), m.at(10, 5), m.at(19, 39), m.at(20, 5)), (0.0, 1.0, 1.0, 0.0));
        // Not in the moving texels: a render of the layer leaves the group's mask out.
        let mut solo = doc.clone();
        drop_unlinked(&mut solo, id);
        assert!(solo.layer(gid).unwrap().mask.as_ref().is_some_and(|m| !m.enabled));
        assert!(doc.layer(gid).unwrap().mask.as_ref().is_some_and(|m| m.enabled), "the document keeps it");
        // The group itself, moved, takes its mask along as before.
        assert!(StillMask::new("t".into(), &doc, gid).is_none());
    }

    #[test]
    fn the_layers_and_the_groups_masks_multiply() {
        let (mut doc, id, _) = doc_in_masked_group();
        // The layer's own unlinked mask shows only x in 15..30: together, 15..20.
        let mut mask = LayerMask::hide_all();
        mask.surface.write_region(Rect::new(15, 0, 30, 40), &vec![1.0; 15 * 40]);
        mask.linked = false;
        doc.layer_mut(id).unwrap().mask = Some(mask);
        let m = StillMask::new("t".into(), &doc, id).unwrap();
        assert_eq!(m.area, Rect::new(15, 0, 20, 40));
    }

    #[test]
    fn the_moved_pixels_show_only_where_the_mask_is() {
        let (doc, id) = doc_with_mask(false);
        let m = StillMask::new("t".into(), &doc, id).unwrap();
        // Opaque red texels drawn over x 0..40 (moved far past the mask on both sides).
        let image = ColorImage::new([4, 4], vec![Color32::RED; 16]);
        let pos = [[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]];
        let uv = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let ctx = egui::Context::default();
        let texels = PreviewTextures::new(&ctx, "t".into(), image.clone(), [1.0, 1.0]);
        let frame = Frame { texels: &texels, pos: &pos, uv: &uv, indices: &[0, 1, 2, 0, 2, 3], opacity: 1.0, quad_scale: 1.0, nearest: false, zoom: 1.0, dragging: false };
        let out = m.draw(&image, [1.0, 1.0], &frame, 1.0, m.area);
        assert_eq!(out.size, [10, 40]);
        assert!(out.pixels.iter().all(|p| *p == Color32::RED), "inside the mask, the moved pixels");
        // Moved off the mask: nothing shows.
        let pos = [[25.0, 0.0], [40.0, 0.0], [40.0, 40.0], [25.0, 40.0]];
        let frame = Frame { pos: &pos, ..frame };
        let out = m.draw(&image, [1.0, 1.0], &frame, 1.0, m.area);
        assert!(out.pixels.iter().all(|p| p.a() == 0));
    }
}

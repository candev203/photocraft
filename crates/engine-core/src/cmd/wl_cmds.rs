//! WL Tools: studio automation tools for PhotoCraft.
//!
//! Includes `wl.multiMockup`: batch template mockup generator for print-on-demand (POD).
//! Iterates through a folder of PSD mockup templates and a folder of design artworks,
//! replaces the unlocked Smart Object in each template, and exports Save-for-Web images.
//!
//! Like the Photoshop script it replaces ("Multi Mockup By SL"), each design is first resized to
//! the pixel size of the Smart Object's own canvas, so the replaced contents land on the
//! template's placement exactly and nothing is cut off at the mask edges.

use std::collections::HashMap;

use photocraft_doc::{Document, Layer, LayerContent, Size, Surface};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::file_cmds::{file_name, import, list_images, read_file, stem};
use crate::{EngineError, Result, Session};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

fn other(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

const TEMPLATE_EXTENSIONS: &[&str] = &["psd", "psb", "pcraft"];
const DESIGN_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff"];

fn is_template(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    TEMPLATE_EXTENSIONS.iter().any(|ext| lower.ends_with(&format!(".{ext}")))
}

fn is_design(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    DESIGN_EXTENSIONS.iter().any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// File type the resized design is saved as before it replaces the contents (the script's
/// "File Type" list). JPEG has no alpha: transparent pixels go over white, as in Photoshop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DesignType {
    Jpeg,
    Png,
}

impl DesignType {
    fn from_id(cmd: &str, id: &str) -> Result<Self> {
        match id.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            other => Err(bad(cmd, format!("unknown fileType `{other}` (jpeg|png)"))),
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

/// How a design is resized to the Smart Object's canvas.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ResizeOptions {
    file_type: DesignType,
    /// Fit inside the canvas keeping the design's proportions (Photoshop's Fit Image, centred);
    /// off stretches it to the canvas exactly.
    keep_aspect: bool,
}

/// Largest side of a design after resizing, a guard against a template with an absurd canvas.
const MAX_SIDE: u32 = 30_000;

/// The size `w`x`h` takes inside a `bw`x`bh` box, proportions kept (up- or down-scaled).
fn fit_size(w: u32, h: u32, bw: u32, bh: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (bw.max(1), bh.max(1));
    }
    let k = (f64::from(bw) / f64::from(w)).min(f64::from(bh) / f64::from(h));
    let tw = ((f64::from(w) * k).round() as u32).clamp(1, bw.max(1));
    let th = ((f64::from(h) * k).round() as u32).clamp(1, bh.max(1));
    (tw, th)
}

/// `bytes` of a design resized for a `bw`x`bh` Smart Object canvas, ready for Replace Contents.
///
/// The result always has the canvas' exact size, so the template's placement (scale, warp,
/// perspective, masks) maps it 1:1. When proportions are kept and the design does not fill the
/// canvas, it is centred on transparent pixels.
fn prepare_design(path: &str, bw: u32, bh: u32, opts: ResizeOptions) -> Result<(String, Vec<u8>)> {
    if bw == 0 || bh == 0 || bw > MAX_SIDE || bh > MAX_SIDE {
        return Err(other(format!("the Smart Object's canvas is {bw}x{bh}px, which can't be resized to")));
    }
    let src = import(&file_name(path), &read_file(path)?)?;
    let (w, h) = (src.size.width, src.size.height);
    let (tw, th) = if opts.keep_aspect { fit_size(w, h, bw, bh) } else { (bw, bh) };

    let mut t = Session::new();
    t.add_document(src, None);
    if (tw, th) != (w, h) {
        t.execute("image.imageSize", json!({"width": tw, "height": th, "resample": "automatic"}))?;
    }
    let resized = t.active().ok_or(EngineError::NoDocument)?.doc.clone();

    // The file type applies as it would to the temporary file the script saves: JPEG drops
    // transparency and is lossy, PNG keeps both.
    let mut export = photocraft_io::ExportOptions::default();
    export.encode.jpeg_quality = 95;
    export.encode.jpeg_chroma_subsampling = false;
    let name = format!("{}.{}", stem(path), opts.file_type.ext());
    let encoded = photocraft_io::export(&resized, &name, &export).map_err(|e| other(format!("can't save the resized design {}: {e}", file_name(path))))?.bytes;
    if (tw, th) == (bw, bh) {
        return Ok((name, encoded));
    }

    // Centre the proportional fit on a transparent canvas of the Smart Object's size.
    let fitted = import(&name, &encoded)?;
    let buf = photocraft_compose::flatten(&fitted);
    let mut canvas = Document::new(stem(path), Size::new(bw, bh), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
    let fmt = canvas.pixel_format();
    let n = fmt.channels();
    let mut data = vec![0.0f32; buf.px.len().checked_mul(n).ok_or_else(|| other("the design is too large"))?];
    for (px, out) in buf.px.iter().zip(data.chunks_exact_mut(n)) {
        photocraft_raster::from_rgba_into(&fmt, *px, out);
    }
    let (ox, oy) = (((bw - tw) / 2) as i32, ((bh - th) / 2) as i32);
    let r = buf.rect;
    let mut surface = Surface::new(fmt);
    if !r.is_empty() {
        surface.write_region(Rect::new(ox + r.x0, oy + r.y0, ox + r.x1, oy + r.y1), &data);
    }
    canvas.layers.push(Layer::new(stem(path), LayerContent::Raster(surface)));
    let png = photocraft_io::export(&canvas, "design.png", &Default::default())
        .map_err(|e| other(format!("can't save the resized design {}: {e}", file_name(path))))?
        .bytes;
    Ok((format!("{}.png", stem(path)), png))
}

/// WL Tools › Multi Mockup…: batch mockup replacement for smart objects.
pub fn multi_mockup(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "wl.multiMockup";

    let tpl_dir = p.get("templates").and_then(Value::as_str).ok_or_else(|| bad(cmd, "missing 'templates' folder"))?;
    let dsg_dir = p.get("designs").and_then(Value::as_str).ok_or_else(|| bad(cmd, "missing 'designs' folder"))?;
    let out_dir = p.get("output").and_then(Value::as_str).ok_or_else(|| bad(cmd, "missing 'output' folder"))?;

    let quality = p.get("quality").and_then(Value::as_i64).unwrap_or(60).clamp(1, 100);
    let format = p.get("format").and_then(Value::as_str).unwrap_or("jpeg");
    let target_layer = p.get("layer").and_then(Value::as_str);
    let resize = p.get("resize").and_then(Value::as_bool).unwrap_or(true);
    let resize_opts = ResizeOptions {
        file_type: DesignType::from_id(cmd, p.get("fileType").and_then(Value::as_str).unwrap_or("jpeg"))?,
        keep_aspect: p.get("keepAspect").and_then(Value::as_bool).unwrap_or(true),
    };

    let all_templates = list_images(tpl_dir).map_err(|e| other(format!("cannot list templates from {tpl_dir}: {e}")))?;
    let templates: Vec<String> = all_templates.into_iter().filter(|path| is_template(path)).collect();
    if templates.is_empty() {
        return Err(other(format!("no PSD, PSB or PCRAFT templates found in '{tpl_dir}'")));
    }

    let all_designs = list_images(dsg_dir).map_err(|e| other(format!("cannot list designs from {dsg_dir}: {e}")))?;
    let designs: Vec<String> = all_designs.into_iter().filter(|path| is_design(path)).collect();
    if designs.is_empty() {
        return Err(other(format!("no PNG, JPG, or WEBP design images found in '{dsg_dir}'")));
    }

    let mut exported_count: usize = 0;
    let mut errors: Vec<String> = Vec::new();

    for tpl_path in &templates {
        let tpl_stem = stem(tpl_path);

        // 1. Open the template PSD
        if let Err(e) = s.execute("file.openAs", json!({"path": tpl_path})) {
            errors.push(format!("failed to open template {}: {e}", file_name(tpl_path)));
            continue;
        }

        // 2. Find the target Smart Object layer
        let smart_id = {
            let Some(active) = s.active() else {
                errors.push(format!("document not active after opening {}", file_name(tpl_path)));
                continue;
            };
            let mut found = None;
            if let Some(target_name) = target_layer {
                for (_, _, layer) in active.doc.walk() {
                    if layer.name.eq_ignore_ascii_case(target_name) {
                        found = Some(layer.id);
                        break;
                    }
                }
            }
            if found.is_none() {
                // Find first unlocked Smart Object layer
                for (_, _, layer) in active.doc.walk() {
                    if matches!(layer.content, LayerContent::Smart(_)) && !layer.locks.position {
                        found = Some(layer.id);
                        break;
                    }
                }
            }
            // Fallback: any Smart Object layer
            if found.is_none() {
                for (_, _, layer) in active.doc.walk() {
                    if matches!(layer.content, LayerContent::Smart(_)) {
                        found = Some(layer.id);
                        break;
                    }
                }
            }
            found
        };

        let Some(layer_id) = smart_id else {
            let _ = s.execute("file.close", json!({}));
            errors.push(format!("template {} has no Smart Object layer", file_name(tpl_path)));
            continue;
        };

        // Select the Smart Object layer so smart object commands are enabled
        if let Err(e) = s.execute("layer.select", json!({"layer": layer_id.0})) {
            let _ = s.execute("file.close", json!({}));
            errors.push(format!("failed to select smart object in {}: {e}", file_name(tpl_path)));
            continue;
        }

        // The pixel size of the Smart Object's own canvas: what each design is resized to.
        let canvas = s.active().and_then(|d| {
            let sm = d.doc.layer(layer_id).and_then(|l| match &l.content {
                LayerContent::Smart(sm) => Some(sm),
                _ => None,
            })?;
            crate::smart_cmds::source_box(&d.doc, sm)
        });
        let canvas_px = canvas.map(|[x0, y0, x1, y1]| ((x1 - x0).round().max(0.0) as u32, (y1 - y0).round().max(0.0) as u32));
        if resize && canvas_px.is_none() {
            errors.push(format!("{}: the Smart Object's contents are unavailable, so designs are placed without resizing", file_name(tpl_path)));
        }
        let mut resized: HashMap<(usize, u32, u32), (String, Vec<u8>)> = HashMap::new();

        // 3. For each design, replace contents and export
        for (dsg_index, dsg_path) in designs.iter().enumerate() {
            let dsg_stem = stem(dsg_path);
            let ext = if format == "png" { "png" } else { "jpeg" };
            let out_file = format!("{out_dir}/{dsg_stem}/{tpl_stem} {dsg_stem}.{ext}");

            // Replace Smart Object content, with the design resized to the canvas first
            let replaced = match canvas_px.filter(|_| resize) {
                Some((bw, bh)) => {
                    let key = (dsg_index, bw, bh);
                    if let std::collections::hash_map::Entry::Vacant(slot) = resized.entry(key) {
                        match prepare_design(dsg_path, bw, bh, resize_opts) {
                            Ok(done) => {
                                slot.insert(done);
                            }
                            Err(e) => {
                                errors.push(format!("resize failed for {} + {}: {e}", file_name(tpl_path), file_name(dsg_path)));
                                continue;
                            }
                        }
                    }
                    match resized.get(&key) {
                        Some((name, bytes)) => crate::smart_cmds::replace_contents_bytes(s, layer_id, name, bytes.clone()).map(|_| ()),
                        None => continue,
                    }
                }
                None => s.execute("layer.smartObjects.replaceContents", json!({"layer": layer_id.0, "path": dsg_path})).map(|_| ()),
            };
            if let Err(e) = replaced {
                errors.push(format!("replace contents failed for {} + {}: {e}", file_name(tpl_path), file_name(dsg_path)));
                continue;
            }

            // Export Save for Web
            if let Err(e) = s.execute(
                "file.export.saveForWebLegacy",
                json!({
                    "path": out_file,
                    "format": format,
                    "quality": quality
                }),
            ) {
                errors.push(format!("export failed for {} + {}: {e}", file_name(tpl_path), file_name(dsg_path)));
                continue;
            }

            exported_count = exported_count.saturating_add(1);
        }

        // 4. Close the template without saving changes
        let _ = s.execute("file.close", json!({}));
    }

    Ok(json!({
        "templates": templates.len(),
        "designs": designs.len(),
        "exported": exported_count,
        "errors": errors
    }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "wl.multiMockup",
            label: "Multi Mockup…",
            menu: &["WL Tools"],
            shortcut: None,
            params: r#"{"templates":folder,"designs":folder,"output":folder,"quality":1..100=60,"format":"jpeg|png"="jpeg","resize":bool=true,"fileType":"jpeg|png"="jpeg","keepAspect":bool=true,"layer":str?} → {"templates":n,"designs":n,"exported":n,"errors":[str]}"#,
            enabled: crate::commands::always,
            run: multi_mockup,
            journal: false,
        },
        // Alias for parity or script execution
        CommandSpec {
            id: "file.scripts.multiMockup",
            label: "Multi Mockup…",
            menu: &[],
            shortcut: None,
            params: r#"{"templates":folder,"designs":folder,"output":folder,"quality":1..100=60,"format":"jpeg|png"="jpeg","resize":bool=true,"fileType":"jpeg|png"="jpeg","keepAspect":bool=true,"layer":str?} → {"templates":n,"designs":n,"exported":n,"errors":[str]}"#,
            enabled: crate::commands::always,
            run: multi_mockup,
            journal: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_params_fail_gracefully() {
        let mut s = crate::session();
        assert!(s.execute("wl.multiMockup", json!({})).is_err());
        assert!(s.execute("wl.multiMockup", json!({"templates": "/nonexistent"})).is_err());
        assert!(s.execute("file.scripts.multiMockup", json!({})).is_err());
    }

    #[test]
    fn extension_checks() {
        assert!(is_template("test.psd"));
        assert!(is_template("TEST.PSD"));
        assert!(is_template("test.psb"));
        assert!(is_template("test.pcraft"));
        assert!(!is_template("test.png"));

        assert!(is_design("art.png"));
        assert!(is_design("ART.JPG"));
        assert!(is_design("art.webp"));
        assert!(!is_design("art.psd"));
    }

    #[test]
    fn multi_mockup_end_to_end() {
        use photocraft_color::{Color, ColorMode, SampleType};
        use photocraft_doc::{Document, Size};

        let temp = tempfile::tempdir().unwrap();
        let tpl_dir = temp.path().join("templates");
        let dsg_dir = temp.path().join("designs");
        let out_dir = temp.path().join("output");
        std::fs::create_dir_all(&tpl_dir).unwrap();
        std::fs::create_dir_all(&dsg_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        // Create a design PNG
        let png_doc = Document::with_background("design1", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::rgba(1.0, 0.0, 0.0, 1.0));
        let png_path = dsg_dir.join("design1.png");
        let png_bytes = photocraft_io::export(&png_doc, "png", &Default::default()).unwrap().bytes;
        std::fs::write(&png_path, &png_bytes).unwrap();

        // Create a template with an embedded smart object
        let mut tpl_doc = Document::new("tshirt", Size::new(16, 16), ColorMode::Rgb, SampleType::U8);
        let so = photocraft_doc::SmartObject::new(
            photocraft_doc::SmartSource::Embedded { file_name: "design1.png".into(), bytes: std::sync::Arc::new(png_bytes) },
            photocraft_geom::Affine::IDENTITY,
            None,
        );
        tpl_doc.layers.push(photocraft_doc::Layer::new("Design Layer", LayerContent::Smart(so)));
        let tpl_path = tpl_dir.join("tshirt.pcraft");
        let tpl_bytes = photocraft_format::save_to_bytes(&tpl_doc, &Default::default()).unwrap();
        std::fs::write(&tpl_path, tpl_bytes).unwrap();

        let mut s = crate::session();
        let res = s
            .execute(
                "wl.multiMockup",
                json!({
                    "templates": tpl_dir.to_str().unwrap(),
                    "designs": dsg_dir.to_str().unwrap(),
                    "output": out_dir.to_str().unwrap(),
                    "quality": 60,
                }),
            )
            .unwrap();

        assert_eq!(res["errors"], serde_json::json!([]));
        assert_eq!(res["templates"], 1);
        assert_eq!(res["designs"], 1);
        assert_eq!(res["exported"], 1);

        let out_file = out_dir.join("design1").join("tshirt design1.jpeg");
        assert!(out_file.exists());
    }

    fn solid_png(dir: &std::path::Path, name: &str, w: u32, h: u32) -> String {
        use photocraft_color::{Color, ColorMode, SampleType};
        let doc = Document::with_background(name, Size::new(w, h), ColorMode::Rgb, SampleType::U8, Color::rgba(1.0, 0.0, 0.0, 1.0));
        let path = dir.join(name);
        std::fs::write(&path, photocraft_io::export(&doc, "png", &Default::default()).unwrap().bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn opaque_pixels(name: &str, bytes: &[u8]) -> (Size, usize) {
        let doc = import(name, bytes).unwrap();
        let buf = photocraft_compose::flatten(&doc);
        (doc.size, buf.px.iter().filter(|p| p[3] > 0.99).count())
    }

    #[test]
    fn fit_size_keeps_proportions_inside_the_box() {
        assert_eq!(fit_size(20, 10, 8, 8), (8, 4));
        assert_eq!(fit_size(10, 20, 8, 8), (4, 8));
        assert_eq!(fit_size(4, 4, 8, 8), (8, 8));
        assert_eq!(fit_size(4000, 1, 8, 8), (8, 1));
        assert_eq!(fit_size(0, 5, 8, 8), (8, 8));
    }

    #[test]
    fn keep_aspect_centres_the_design_on_a_transparent_canvas() {
        let temp = tempfile::tempdir().unwrap();
        let path = solid_png(temp.path(), "wide.png", 20, 10);
        let opts = ResizeOptions { file_type: DesignType::Png, keep_aspect: true };
        let (name, bytes) = prepare_design(&path, 8, 8, opts).unwrap();
        assert!(name.ends_with(".png"));
        let (size, opaque) = opaque_pixels(&name, &bytes);
        assert_eq!((size.width, size.height), (8, 8));
        assert_eq!(opaque, 8 * 4, "the design fills 8x4 of the 8x8 canvas, the rest stays transparent");
    }

    #[test]
    fn without_keep_aspect_the_design_fills_the_canvas() {
        let temp = tempfile::tempdir().unwrap();
        let path = solid_png(temp.path(), "wide.png", 20, 10);
        let opts = ResizeOptions { file_type: DesignType::Png, keep_aspect: false };
        let (name, bytes) = prepare_design(&path, 8, 8, opts).unwrap();
        let (size, opaque) = opaque_pixels(&name, &bytes);
        assert_eq!((size.width, size.height), (8, 8));
        assert_eq!(opaque, 64);
    }

    #[test]
    fn jpeg_file_type_saves_a_jpeg_of_the_canvas_size() {
        let temp = tempfile::tempdir().unwrap();
        let path = solid_png(temp.path(), "tall.png", 10, 20);
        let opts = ResizeOptions { file_type: DesignType::Jpeg, keep_aspect: false };
        let (name, bytes) = prepare_design(&path, 8, 8, opts).unwrap();
        assert!(name.ends_with(".jpg"));
        assert_eq!(opaque_pixels(&name, &bytes).0, Size::new(8, 8));
    }

    #[test]
    fn resize_rejects_bad_input() {
        let opts = ResizeOptions { file_type: DesignType::Png, keep_aspect: true };
        assert!(prepare_design("/nonexistent/x.png", 8, 8, opts).is_err());
        assert!(prepare_design("/nonexistent/x.png", 0, 8, opts).is_err());
        assert!(DesignType::from_id("wl.multiMockup", "gif").is_err());
        let mut s = crate::session();
        assert!(s.execute("wl.multiMockup", json!({"templates": "/a", "designs": "/b", "output": "/c", "fileType": "bmp"})).is_err());
    }

    #[test]
    fn mismatched_design_size_is_resized_to_the_smart_object_canvas() {
        use photocraft_color::{ColorMode, SampleType};
        let temp = tempfile::tempdir().unwrap();
        let (tpl_dir, dsg_dir, out_dir) = (temp.path().join("t"), temp.path().join("d"), temp.path().join("o"));
        for d in [&tpl_dir, &dsg_dir, &out_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        solid_png(&dsg_dir, "big.png", 40, 20);
        let inner = std::fs::read(solid_png(temp.path(), "inner.png", 8, 8)).unwrap();
        let mut tpl = Document::new("mug", Size::new(8, 8), ColorMode::Rgb, SampleType::U8);
        let so = photocraft_doc::SmartObject::new(
            photocraft_doc::SmartSource::Embedded { file_name: "inner.png".into(), bytes: std::sync::Arc::new(inner) },
            photocraft_geom::Affine::IDENTITY,
            None,
        );
        tpl.layers.push(photocraft_doc::Layer::new("Design", LayerContent::Smart(so)));
        std::fs::write(tpl_dir.join("mug.pcraft"), photocraft_format::save_to_bytes(&tpl, &Default::default()).unwrap()).unwrap();

        let mut s = crate::session();
        let res = s
            .execute(
                "wl.multiMockup",
                json!({"templates": tpl_dir.to_str().unwrap(), "designs": dsg_dir.to_str().unwrap(), "output": out_dir.to_str().unwrap(), "fileType": "png", "keepAspect": true}),
            )
            .unwrap();
        assert_eq!(res["errors"], json!([]));
        assert_eq!(res["exported"], 1);
        assert!(out_dir.join("big").join("mug big.jpeg").exists());
    }
}

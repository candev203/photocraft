//! File › Export › Export As… (and Quick Export as PNG): format, quality, transparency and scale,
//! with a preview and an estimated file size. The estimate encodes a small proxy and scales by
//! pixel count, so the dialog stays instant on 36 MP documents.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;

use craft_cms::Profile;
use photocraft_doc::{ColorMode, Document};
use serde_json::{Map, Value, json};

use photocraft_engine::export_preset_cmds::{DEFAULT_RESAMPLE, RESAMPLE, export_resample};

use crate::state::DialogKind;
use crate::theme::Tokens;
use crate::{ExportSettings, PhotocraftApp};

const FORMATS: [(&str, &str); 7] = [("png", "PNG"), ("jpg", "JPG"), ("webp", "WebP"), ("tif", "TIFF"), ("tga", "TGA"), ("ico", "ICO"), ("jxl", "JPEG XL")];

/// Preferences ▸ remembered dialog settings: Export As writes the settings it was used with
/// last under its command id and seeds the next dialog from them, as Fill, Liquify and the
/// filter dialogs do.
pub(crate) const COMMAND: &str = "file.export.exportAs";

/// The dialog's own settings: what Export As remembers for next time and what an action records
/// with the destination (#7207).
const SETTINGS: [&str; 14] = [
    "format",
    "quality",
    "lossless",
    "transparency",
    "scale",
    "resample",
    "metadata",
    "tgaBits",
    "sizing",
    "width",
    "height",
    "lockAspect",
    "profile",
    "embedProfile",
];

fn settings_of(f: &Map<String, Value>) -> Map<String, Value> {
    SETTINGS.iter().filter_map(|k| f.get(*k).map(|v| ((*k).to_string(), v.clone()))).collect()
}

/// Whether `v` is a value the dialog's `key` control can hold: what a remembered setting is
/// seeded from and what a recorded Export As step replays with (#7207).
fn valid_setting(key: &str, v: &Value) -> bool {
    let num = |lo: f64, hi: f64| v.as_f64().is_some_and(|x| x.is_finite() && (lo..=hi).contains(&x));
    let one_of = |options: &[&str]| v.as_str().is_some_and(|s| options.contains(&s));
    match key {
        "format" => v.as_str().is_some_and(|s| FORMATS.iter().any(|(k, _)| *k == s)),
        "quality" => num(1.0, 100.0),
        "scale" => num(1.0, 1000.0),
        "width" | "height" => num(1.0, MAX_PX),
        "lossless" | "transparency" | "lockAspect" | "embedProfile" => v.is_boolean(),
        "resample" => v.as_str().is_some_and(|s| export_resample(s).is_ok()),
        "metadata" => one_of(&["none", "exif", "all"]),
        "tgaBits" => one_of(&["auto", "24", "32"]),
        "sizing" => one_of(&["scale", "pixels"]),
        "profile" => one_of(&["document", "srgb"]),
        _ => false,
    }
}

/// The dialog is seeded from the settings it was used with last (see [`COMMAND`]); a value that
/// no longer matches a control (a hand-edited preferences file) is left at its default.
fn seed_remembered(app: &PhotocraftApp, f: &mut Map<String, Value>) {
    let Some(Value::Object(saved)) = app.session.prefs().dialogs.get(COMMAND) else { return };
    for key in SETTINGS {
        let Some(v) = saved.get(key).filter(|v| valid_setting(key, v)) else { continue };
        // Numbers as the dialog's fields hold them; pixel sizes are whole pixels.
        let v = match (key, v.as_f64()) {
            ("width" | "height", Some(x)) => json!(x.round()),
            (_, Some(x)) => json!(x),
            _ => v.clone(),
        };
        f.insert(key.into(), v);
    }
    if let Some(rows) = saved.get("scaleAll").filter(|v| valid_scale_rows(v)) {
        f.insert("scaleAll".into(), rows.clone());
    }
}

/// Scale All's sizes, in the menu's order.
const SCALE_SIZES: [&str; 11] = ["0.1x", "0.25x", "0.3x", "0.33x", "0.5x", "0.75x", "1x", "1.25x", "1.5x", "2x", "3x"];
/// The sizes + adds, as measured: the first one no row has yet (0.3x is never added).
const SCALE_ADD_ORDER: [&str; 9] = ["0.5x", "0.75x", "0.25x", "2x", "0.33x", "1.5x", "0.1x", "3x", "1.25x"];
/// Scale All's row limit, as measured.
const MAX_SCALE_ROWS: usize = 10;
/// Rows shown before the list scrolls, as measured.
const SCALE_ROWS_SHOWN: f32 = 7.0;

/// Whether `v` is a Scale All row list: 1..=10 rows of a listed size and a suffix.
fn valid_scale_rows(v: &Value) -> bool {
    v.as_array().is_some_and(|rows| {
        (1..=MAX_SCALE_ROWS).contains(&rows.len())
            && rows.iter().all(|r| {
                r.get("size").and_then(Value::as_str).is_some_and(|s| SCALE_SIZES.contains(&s))
                    && r.get("suffix").and_then(Value::as_str).is_some_and(|s| s.chars().count() <= 64)
            })
    })
}

/// The dialog's Scale All rows as (size, suffix); one 1x row with no suffix by default.
fn scale_rows(f: &Map<String, Value>) -> Vec<(String, String)> {
    let row = |r: &Value| (r["size"].as_str().unwrap_or("1x").to_string(), r["suffix"].as_str().unwrap_or_default().to_string());
    match f.get("scaleAll").filter(|v| valid_scale_rows(v)).and_then(Value::as_array) {
        Some(rows) => rows.iter().map(row).collect(),
        None => vec![("1x".into(), String::new())],
    }
}

fn scale_rows_value(rows: &[(String, String)]) -> Value {
    Value::Array(rows.iter().map(|(size, suffix)| json!({"size": size, "suffix": suffix})).collect())
}

/// The row + adds: the next unused size with an `@<size>` suffix, none at the limit.
fn next_scale_row(rows: &[(String, String)]) -> Option<(String, String)> {
    if rows.len() >= MAX_SCALE_ROWS {
        return None;
    }
    SCALE_ADD_ORDER.iter().find(|s| !rows.iter().any(|(size, _)| size == *s)).map(|s| ((*s).to_string(), format!("@{s}")))
}

fn scale_factor(size: &str) -> f64 {
    size.strip_suffix('x').and_then(|v| v.parse().ok()).filter(|v: &f64| v.is_finite() && *v > 0.0).unwrap_or(1.0)
}

/// The dialog settings `f` with the export size multiplied by `factor` (a Scale All row).
fn scaled_fields(f: &Map<String, Value>, factor: f64) -> Map<String, Value> {
    let mut out = f.clone();
    if (factor - 1.0).abs() > f64::EPSILON {
        out.insert("scale".into(), json!(n(f, "scale", 100.0) * factor));
        for key in ["width", "height"] {
            if let Some(v) = f.get(key).and_then(Value::as_f64) {
                out.insert(key.into(), json!((v * factor).round().max(1.0)));
            }
        }
    }
    out
}

/// A row's suffix as part of a file name: characters a file name can't hold become `_`.
fn file_suffix(suffix: &str) -> String {
    suffix.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect()
}

/// Export As › Scale All: one row per output size, each a Size and a Suffix, with + to add the
/// next size and a trash button per row (greyed while one row is left).
fn scale_all_fields(ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let t = Tokens::get(ui.ctx());
    let mut rows = scale_rows(f);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tl!("Scale All")).font(crate::theme::semibold(12.0)).color(t.text));
        if crate::icons::button(ui, "plus", 20.0, false, tl!("Add a size")).clicked()
            && let Some(row) = next_scale_row(&rows)
        {
            rows.push(row);
        }
    });
    let sizes: Vec<(String, &str)> = SCALE_SIZES.iter().map(|s| ((*s).to_string(), *s)).collect();
    let single = rows.len() == 1;
    let mut remove = None;
    let row_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    egui::ScrollArea::vertical().id_salt("export-scale-all").max_height(row_height * SCALE_ROWS_SHOWN).show(ui, |ui| {
        for (i, (size, suffix)) in rows.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let n = (i + 1).to_string();
                let name = crate::i18n::fmt(tl!("Size {n}"), &[("n", &n)]);
                crate::widgets::dropdown_literal(ui, &format!("export-scale-size-{i}"), &name, size, &sizes, 70.0);
                let name = crate::i18n::fmt(tl!("Suffix {n}"), &[("n", &n)]);
                // At most the accepted length (`valid_scale_rows`): a longer one would discard the whole list.
                ui.add(egui::TextEdit::singleline(suffix).desired_width(110.0).char_limit(64).hint_text(tl!("Suffix"))).accessible_name(&name);
                let name = crate::i18n::fmt(tl!("Remove size {n}"), &[("n", &n)]);
                if ui.add_enabled_ui(!single, |ui| crate::icons::button(ui, "trash", 20.0, false, &name)).inner.clicked() {
                    remove = Some(i);
                }
            });
        }
    });
    if let Some(i) = remove {
        rows.remove(i);
    }
    f.insert("scaleAll".into(), scale_rows_value(&rows));
    ui.add_space(8.0);
}

/// Record the settings for the next Export As (see [`seed_remembered`]).
fn remember(app: &mut PhotocraftApp, f: &Map<String, Value>) {
    let mut saved = settings_of(f);
    // Scale All's rows are remembered but not recorded with an action's single destination.
    if let Some(rows) = f.get("scaleAll").filter(|v| valid_scale_rows(v)) {
        saved.insert("scaleAll".into(), rows.clone());
    }
    app.session.prefs.edit(|p| {
        p.dialogs.insert(COMMAND.into(), Value::Object(saved));
    });
}

pub fn open(app: &mut PhotocraftApp) -> Result<u64, String> {
    let size = app.session.active().ok_or("no document")?.doc.size;
    open_sized(app, size.width, size.height)
}

/// The dialog with its size fields fitted to a `src_w` × `src_h` source: the document, or the
/// layer Layer › Export As exports. Fitting the document first would replace a remembered pixel
/// size the document can't take with the percent, even when the layer can take it.
fn open_sized(app: &mut PhotocraftApp, src_w: u32, src_h: u32) -> Result<u64, String> {
    let mut f = Map::new();
    f.insert("__export".into(), json!(true));
    f.insert("__label".into(), json!("Export As"));
    f.insert("format".into(), json!("png"));
    f.insert("quality".into(), json!(app.session.prefs().export.jpeg_quality));
    f.insert("lossless".into(), json!(app.session.prefs().export.webp_lossless));
    f.insert("transparency".into(), json!(true));
    f.insert("scale".into(), json!(100));
    f.insert("resample".into(), json!(DEFAULT_RESAMPLE));
    f.insert("metadata".into(), json!("none"));
    f.insert("tgaBits".into(), json!("auto"));
    f.insert("sizing".into(), json!("scale"));
    f.insert("lockAspect".into(), json!(true));
    f.insert("profile".into(), json!("srgb"));
    f.insert("embedProfile".into(), json!(true));
    f.insert("width".into(), json!(src_w));
    f.insert("height".into(), json!(src_h));
    f.insert("__w".into(), json!(src_w));
    f.insert("__h".into(), json!(src_h));
    seed_remembered(app, &mut f);
    fit_size(&mut f, f64::from(src_w), f64::from(src_h));
    Ok(app.ui.open_dialog(DialogKind::Command, f))
}

/// The size fields for exporting a `src_w` × `src_h` source. A remembered percent scales it.
/// Remembered exact pixels with Constrain proportions keep their width and take the height from
/// this source, as ticking the checkbox does: the last export's proportions would stretch an
/// image of another shape (#8738). Unlinked, the exact pixels are the size the user asked for.
/// A linked width this source can't reach within the Scale field's 1..=1000 % falls back to the
/// remembered percent.
fn fit_size(f: &mut Map<String, Value>, src_w: f64, src_h: f64) {
    if s(f, "sizing") == "pixels" && f.contains_key("width") && f.contains_key("height") {
        if !f.get("lockAspect").and_then(Value::as_bool).unwrap_or(true) {
            return;
        }
        if let Ok(size) = resize_from_side(src_w, src_h, n(f, "width", src_w.max(1.0)), n(f, "height", src_h.max(1.0)), true, true)
            && (1.0..=1000.0).contains(&size.scale)
        {
            write_size(f, size, "pixels");
            return;
        }
    }
    if let Ok(size) = resize_from_scale(src_w, src_h, n(f, "scale", 100.0)) {
        f.insert("width".into(), json!(size.width));
        f.insert("height".into(), json!(size.height));
        if (n(f, "scale", 100.0) - size.scale).abs() > 1e-9 {
            f.insert("scale".into(), json!(size.scale));
        }
        f.insert("sizing".into(), json!("scale"));
    }
}

/// Whether Enter answers the dialog with `f` as its fields the way its default button does. Export
/// As starts only from a click on Export, as in Photoshop: Enter, with no text field taking it,
/// leaves the dialog open (#13740). Every other dialog keeps Enter = OK.
pub(crate) fn enter_confirms(f: &Map<String, Value>) -> bool {
    !f.contains_key("__export")
}

/// Layer › Export As…: the same dialog for just the active layer (trimmed to its pixels).
pub fn open_layer(app: &mut PhotocraftApp, layer: photocraft_doc::LayerId) -> Result<u64, String> {
    let st = app.session.active().ok_or("no document")?;
    let ldoc = photocraft_engine::layer_menu_cmds::layer_document(&st.doc, layer).map_err(|e| e.to_string())?;
    // The size fields follow the layer's trimmed size, so the dialog shows and edits the size
    // the layer exports at.
    let id = open_sized(app, ldoc.size.width, ldoc.size.height)?;
    if let Some(d) = app.ui.dialogs.iter_mut().find(|d| d.id == id) {
        let f = &mut d.fields;
        f.insert("__layer".into(), json!(layer.0));
        f.insert("__label".into(), json!(crate::i18n::fmt(crate::i18n::t("Export As: {name}"), &[("name", &ldoc.name)])));
    }
    Ok(id)
}

/// Layer › Export As… with several layers (artboards, say) selected: the same dialog, then one
/// file per layer with its settings (#3629). The preview shows the first layer.
pub fn open_layers(app: &mut PhotocraftApp, layers: &[photocraft_doc::LayerId]) -> Result<u64, String> {
    let n = match layers {
        [] => return Err("no selected layers".into()),
        [one] => return open_layer(app, *one),
        _ => layers.len(),
    };
    // The dialog opens on the first layer with pixels: an empty, adjustment or off-canvas layer
    // at the bottom of the selection no longer stops it (#14806).
    // Only an empty layer is skipped: any other failure (an unknown id, say) is the answer, whether or
    // not a valid layer follows it.
    let st = app.session.active().ok_or("no document")?;
    let mut first = None;
    for id in layers {
        match photocraft_engine::layer_menu_cmds::layer_document(&st.doc, *id) {
            Ok(_) => first = first.or(Some(*id)),
            Err(e) if photocraft_engine::layer_menu_cmds::is_empty_layer(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let first = first.ok_or_else(|| tl!(NO_VALID_ASSET).to_string())?;
    let id = open_layer(app, first)?;
    if let Some(d) = app.ui.dialogs.iter_mut().find(|d| d.id == id) {
        let all_ids = json!(layers.iter().map(|l| l.0).collect::<Vec<_>>());
        d.fields.insert("__layers".into(), all_ids.clone());
        d.fields.insert("__selected_layers".into(), all_ids);
        d.fields.insert(ACTIVE.into(), json!([first.0]));
        let template = "Export As: {n} layers";
        d.fields.insert("__label".into(), json!(crate::i18n::fmt(tl!(template), &[("n", &n.to_string())])));
    }
    Ok(id)
}

/// What a several-layer export says when no selected layer has pixels, as in the reference
/// application.
const NO_VALID_ASSET: &str = "No valid asset to export. Please resolve any warnings and try again.";

/// The export documents of the selected `ids` that have pixels on the canvas, in order. Empty,
/// adjustment and off-canvas layers are skipped (#14806); any other failure is still an error,
/// and so is a selection with nothing left to export.
fn exportable_layers(doc: &Document, ids: &[photocraft_doc::LayerId]) -> Result<Vec<(photocraft_doc::LayerId, Document)>, String> {
    let mut docs = Vec::new();
    for id in ids {
        match photocraft_engine::layer_menu_cmds::layer_document(doc, *id) {
            Ok(d) => docs.push((*id, d)),
            Err(e) if photocraft_engine::layer_menu_cmds::is_empty_layer(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    if docs.is_empty() {
        return Err(tl!(NO_VALID_ASSET).into());
    }
    Ok(docs)
}

#[cfg(test)]
mod layer_empty_skip_tests;
#[cfg(test)]
mod layer_folder_export_tests;

/// Layer › Quick Export as PNG.
pub fn quick_export_layer_png(app: &mut PhotocraftApp, layer: photocraft_doc::LayerId) -> Result<Value, String> {
    let mut f = Map::new();
    f.insert("format".into(), json!("png"));
    f.insert("transparency".into(), json!(true));
    f.insert("scale".into(), json!(100));
    f.insert("__layer".into(), json!(layer.0));
    confirm(app, &f)
}

/// Export each selected layer separately, with one destination prompt for the batch: a folder,
/// with each file named after its layer, as Photoshop does (on the web, where there are no
/// folders, the chosen name names the first file and the rest get numbered sibling names).
pub fn quick_export_selected_layers_png(app: &mut PhotocraftApp) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let layers = st.selected_layers().to_vec();
    if layers.len() == 1 {
        return quick_export_layer_png(app, layers[0]);
    }
    if layers.is_empty() {
        return Err("no selected layers".into());
    }
    let suggested = format!("{}.png", export_name(&st.doc.name));
    export_batch(
        app,
        &layers,
        |_| "png".into(),
        "",
        suggested,
        |app, _, doc, path| {
            if !path.to_ascii_lowercase().ends_with(".png") {
                return Err("Quick Export as PNG writes .png files".into());
            }
            let export = app.services.export.as_ref().ok_or("no exporter configured")?;
            let (bytes, warnings) = export(doc, path, &ExportSettings { xmp_all: false, ..Default::default() })?;
            let write = app.services.write.as_mut().ok_or("no writer configured")?;
            write(path, &bytes)?;
            crate::notices::io_warnings(app, &format!("Exported {}", crate::file_open::display_name(path)), &warnings);
            Ok(json!({"path": path, "bytes": bytes.len(), "warnings": warnings}))
        },
    )
}

/// Exports each of `layers` (a layer, or a group's composite) as its own file with `write_one`,
/// after one prompt; each file takes the extension `ext_of` gives its layer and its layer's name
/// plus `suffix`. The layers are captured now, so changing the selection or the document
/// while the dialog is open can't change what is exported. Empty layers and groups are skipped
/// (and counted in the status); only a selection with nothing to export is an error.
fn export_batch(
    app: &mut PhotocraftApp,
    layers: &[photocraft_doc::LayerId],
    ext_of: impl Fn(photocraft_doc::LayerId) -> String,
    suffix: &str,
    suggested: String,
    write_one: impl Fn(&mut PhotocraftApp, photocraft_doc::LayerId, &Document, &str) -> Result<Value, String> + 'static,
) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    // Empty layers are skipped; any other failure (a layer that isn't there) is an error.
    let docs = exportable_layers(&st.doc, layers)?;
    let skipped = layers.len().saturating_sub(docs.len());
    let names: Vec<String> = docs.iter().map(|(_, d)| format!("{}{suffix}", d.name)).collect();
    let exts: Vec<String> = docs.iter().map(|(id, _)| ext_of(*id)).collect();
    let write_all = move |app: &mut PhotocraftApp, paths: Vec<String>| -> Result<Value, String> {
        let mut exported = Vec::new();
        for ((id, doc), path) in docs.iter().zip(paths) {
            crate::app::ensure_memory_to_save(doc, &path)?;
            exported.push(write_one(app, *id, doc, &path)?);
        }
        let template = "Exported {n} files";
        let mut status = crate::i18n::fmt(tl!(template), &[("n", &exported.len().to_string())]);
        if skipped > 0 {
            let template = "Empty layers skipped: {n}";
            status = format!("{status} · {}", crate::i18n::fmt(tl!(template), &[("n", &skipped.to_string())]));
        }
        app.ui.status = status;
        app.ui.status_error = false;
        Ok(json!({"files": exported, "skipped": skipped}))
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = suggested;
        // One file left to write keeps the save dialog, named after its layer.
        if let ([name], [ext]) = (names.as_slice(), exts.as_slice()) {
            let suggested = format!("{}.{ext}", export_name(name));
            return app.pick_export(&suggested, move |app, path| write_all(app, vec![path]));
        }
        app.ask_folder(move |app, dir| {
            let paths = folder_paths(&dir, &names, &exts);
            write_all(app, paths)
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        app.pick_export(&suggested, move |app, path| write_all(app, batch_paths(&path, &names, &exts)))
    }
}

/// The files written into `dir`: each of `names` with its extension in `exts`, numbered rather
/// than replacing a file there or another of the batch (see [`folder_file_names`]).
#[cfg(not(target_arch = "wasm32"))]
fn folder_paths(dir: &str, names: &[String], exts: &[String]) -> Vec<String> {
    let dir = std::path::Path::new(dir);
    folder_file_names(names, exts, |file| entry_exists(&dir.join(file))).into_iter().map(|file| dir.join(file).to_string_lossy().into_owned()).collect()
}

/// The file names several layers get, for `names` in document order (bottom to top). Equal names
/// are numbered in Layers panel order: the upper layer keeps the name, the next ones down get
/// `-1`, `-2`, … skipping a name another layer has or that `exists` in the folder. Names are
/// compared upper-cased and lower-cased (a final sigma `ς` and `σ`, `K` and the Kelvin sign are one
/// name), as a case-insensitive volume (a default Windows or macOS one) treats `Logo` and `logo`
/// as one file.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn folder_file_names(names: &[String], exts: &[String], exists: impl Fn(&str) -> bool) -> Vec<String> {
    // A name is taken when its upper-cased or its lower-cased form is: upper-casing joins `σ` and
    // `ς` (Windows folds that way), lower-casing joins `K` and the Kelvin sign (APFS). Neither alone
    // catches both.
    let taken = |used: &std::collections::HashSet<String>, file: &str| used.contains(&file.to_uppercase()) || used.contains(&file.to_lowercase());
    let mut used = std::collections::HashSet::new();
    let mut out = vec![String::new(); names.len()];
    for (i, (name, ext)) in names.iter().zip(exts).enumerate().rev() {
        let name = export_name(name);
        let mut file = format!("{name}.{ext}");
        for n in 1..=10_000u32 {
            if !taken(&used, &file) && !exists(&file) {
                break;
            }
            file = format!("{name}-{n}.{ext}");
        }
        used.insert(file.to_uppercase());
        used.insert(file.to_lowercase());
        out[i] = file;
    }
    out
}

/// Is there anything at `path`? A link counts, even one to nothing: the writer would follow it.
#[cfg(not(target_arch = "wasm32"))]
fn entry_exists(path: &std::path::Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The Suffix field as it goes into file names: no path separators or other characters a file
/// name can't hold.
fn export_name_suffix(suffix: &str) -> String {
    suffix.chars().take(40).map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect()
}

/// The first 80 characters of `name`, each control character and each character a file name
/// can't hold (`< > : " / \ | ? *`) turned into `_`.
fn file_name_chars(name: &str) -> String {
    name.chars().take(80).map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect()
}

fn export_name(name: &str) -> String {
    let name = file_name_chars(name);
    let name = name.trim().trim_matches('.');
    if name.is_empty() { "layer".into() } else { name.into() }
}

/// A single layer's export name: like [`export_name`], but boundary spaces and dots stay as the
/// name holds them; only a name that is empty or nothing but dots and whitespace falls back to
/// "layer".
fn layer_export_name(name: &str) -> String {
    let name = file_name_chars(name);
    if name.chars().all(|c| c.is_whitespace() || c == '.') { "layer".into() } else { name }
}

/// The files a multi-layer export writes: the chosen path, then numbered siblings named after
/// each layer, each in its own format (`exts`, else the chosen path's).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn batch_paths(path: &str, names: &[String], exts: &[String]) -> Vec<String> {
    let first = std::path::Path::new(path);
    let parent = first.parent().unwrap_or_else(|| std::path::Path::new(""));
    let stem = first.file_stem().and_then(|s| s.to_str()).unwrap_or("layers");
    let chosen = first.extension().and_then(|e| e.to_str()).unwrap_or("png");
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if i == 0 {
                return path.to_string();
            }
            let ext = exts.get(i).map_or(chosen, String::as_str);
            let name = export_name(name);
            let candidate = parent.join(format!("{stem}-{}-{name}.{ext}", i + 1));
            // The first file's overwrite is handled by the Save dialog; never overwrite sibling
            // files silently on desktop. Downloads on the web are named by the browser.
            #[cfg(not(target_arch = "wasm32"))]
            let candidate = {
                let mut candidate = candidate;
                let mut suffix = 1u64;
                // A name any entry occupies is taken, a symlink (even a dangling one) included: the writer
                // follows links, so one planted here would redirect the export.
                while candidate.symlink_metadata().is_ok() {
                    candidate = parent.join(format!("{stem}-{}-{name}-{suffix}.{ext}", i + 1));
                    suffix = suffix.saturating_add(1);
                }
                candidate
            };
            candidate.to_string_lossy().into_owned()
        })
        .collect()
}

/// The document a dialog exports: the whole image, or one layer (`__layer`).
fn source_document_from(doc: Arc<Document>, f: &Map<String, Value>) -> Result<Arc<Document>, String> {
    match f.get("__layer").and_then(Value::as_u64) {
        Some(id) => photocraft_engine::layer_menu_cmds::layer_document(&doc, photocraft_doc::LayerId(id)).map(Arc::new).map_err(|e| e.to_string()),
        None => Ok(doc),
    }
}

fn source_document(app: &PhotocraftApp, f: &Map<String, Value>) -> Result<Arc<Document>, String> {
    source_document_from(app.session.active().ok_or("no document")?.doc.clone(), f)
}

/// The profile the document's pixels are in: its embedded one when it matches the colour mode,
/// else the working space, so an untagged document converts to sRGB from what it displays in.
fn effective_source_profile(app: &PhotocraftApp, doc: &Document) -> Arc<Profile> {
    doc.icc_profile
        .as_ref()
        .and_then(|bytes| photocraft_engine::color_cmds::profile_from_bytes(bytes).ok())
        .filter(|profile| profile.color_space == photocraft_engine::color_cmds::mode_space(doc.mode))
        .unwrap_or_else(|| app.session.color.working(doc.mode))
}

fn s(f: &Map<String, Value>, k: &str) -> String {
    f.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}
fn n(f: &Map<String, Value>, k: &str, d: f64) -> f64 {
    f.get(k).and_then(Value::as_f64).unwrap_or(d)
}

/// Image Size's method for the exported copy (Export As › Resample). A missing choice is
/// Photoshop's default, Bicubic Automatic; an unknown one is an error, never a silent Bicubic.
/// The preview proxy (`max_side`) resamples bilinearly to stay fast, except for Nearest
/// Neighbor, whose hard pixel edges are the point of choosing it and cost nothing extra.
fn resample_method(f: &Map<String, Value>, max_side: Option<u32>) -> Result<&'static str, String> {
    let chosen = match f.get("resample") {
        None | Some(Value::Null) => DEFAULT_RESAMPLE,
        Some(v) => export_resample(v.as_str().ok_or("resample must be a string")?)?,
    };
    Ok(if max_side.is_some() && chosen != "nearest" { "bilinear" } else { chosen })
}

/// Whether the dialog asks for Nearest Neighbor (the preview then magnifies without smoothing).
fn nearest(f: &Map<String, Value>) -> bool {
    f.get("resample").and_then(Value::as_str) == Some("nearest")
}

/// The document as exported: scaled (engine Image Size, with the dialog's Resample method) and
/// flattened over white when transparency is off or the format has no alpha.
fn export_document(doc: &Document, f: &Map<String, Value>, max_side: Option<u32>, source_profile: &Profile) -> Result<Document, String> {
    let resample = resample_method(f, max_side)?;
    let srgb = s(f, "profile") == "srgb";
    let mut copy = doc.clone();
    if srgb {
        copy.icc_profile = Some(source_profile.to_bytes());
    }
    let mut session = photocraft_engine::Session::new();
    session.add_document(copy, None);
    if srgb && (doc.mode != ColorMode::Rgb || !source_profile.same_bytes(craft_cms::Builtin::Srgb.profile())) {
        session.execute("edit.convertToProfile", json!({"profile": "srgb", "intent": "relative", "bpc": true})).map_err(|e| e.to_string())?;
    }
    let (w, h) = export_pixels(f64::from(doc.size.width), f64::from(doc.size.height), f, max_side)?;
    if s_fmt(f) == "ico" && (w > 256.0 || h > 256.0) && max_side.is_none() {
        return Err("ICO export is limited to 256 × 256 pixels; reduce the export scale".into());
    }
    if (w - doc.size.width as f64).abs() >= 1.0 || (h - doc.size.height as f64).abs() >= 1.0 {
        session.execute("image.imageSize", json!({"width": w, "height": h, "resample": resample})).map_err(|e| e.to_string())?;
    }
    let fmt = s_fmt(f);
    if !f.get("transparency").and_then(Value::as_bool).unwrap_or(true) || fmt == "jpg" {
        session.execute("layer.flattenImage", json!({})).map_err(|e| e.to_string())?;
    }
    session.active().map(|d| (*d.doc).clone()).ok_or_else(|| "export failed".into())
}

/// The exported pixel size: each side scaled and rounded on its own, never below 1 px. The
/// dialog's size label and `export_document` share it so the label names the file's real size.
fn scaled_size(w: f64, h: f64, scale: f64) -> (f64, f64) {
    ((w * scale).round().max(1.0), (h * scale).round().max(1.0))
}

/// Largest side Export As will ask Image Size for. The same cap `image.imageSize` enforces.
pub(crate) const MAX_PX: f64 = 300_000.0;

/// Pixel size, percent scale and whether the two sides stay linked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ExportSize {
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) scale: f64,
}

fn finite_px(v: f64) -> Result<f64, String> {
    if !v.is_finite() || !(1.0..=MAX_PX).contains(&v) {
        return Err(format!("export size must be within 1..={MAX_PX} pixels"));
    }
    Ok(v.round())
}

/// Percent scale applied to both sides. `scale` is a percent in 1..=1000.
pub(crate) fn resize_from_scale(src_w: f64, src_h: f64, scale: f64) -> Result<ExportSize, String> {
    if !scale.is_finite() || !(1.0..=1000.0).contains(&scale) {
        return Err("scale must be within 1..=1000 percent".into());
    }
    let (width, height) = scaled_size(src_w.max(1.0), src_h.max(1.0), scale / 100.0);
    if width > MAX_PX || height > MAX_PX {
        return Err(format!("export size must be within 1..={MAX_PX} pixels"));
    }
    Ok(ExportSize { width, height, scale })
}

/// An edited side. With `lock`, the other side keeps the source aspect, never below 1 px (as
/// [`scaled_size`]); otherwise it stays.
pub(crate) fn resize_from_side(src_w: f64, src_h: f64, width: f64, height: f64, lock: bool, edited_width: bool) -> Result<ExportSize, String> {
    let src_w = src_w.max(1.0);
    let src_h = src_h.max(1.0);
    let (width, height) = if edited_width {
        let width = finite_px(width)?;
        let height = if lock { finite_px((src_h * width / src_w).max(1.0))? } else { finite_px(height)? };
        (width, height)
    } else {
        let height = finite_px(height)?;
        let width = if lock { finite_px((src_w * height / src_h).max(1.0))? } else { finite_px(width)? };
        (width, height)
    };
    let scale = if edited_width { width / src_w * 100.0 } else { height / src_h * 100.0 };
    Ok(ExportSize { width, height, scale })
}

/// The pixels `export_document` resizes to. Explicit width and height win; otherwise the percent
/// scale does, and a preview limit shrinks the long side before rounding (the same reduction the
/// scale path used before pixel fields existed).
fn export_pixels(src_w: f64, src_h: f64, f: &Map<String, Value>, max_side: Option<u32>) -> Result<(f64, f64), String> {
    // Exact pixels apply only in pixel mode. Scale mode keeps the percent, so each layer in a
    // multi-layer export is scaled from its own size rather than forced to the preview's pixels.
    let explicit = if s(f, "sizing") == "pixels" { f.get("width").and_then(Value::as_f64).zip(f.get("height").and_then(Value::as_f64)) } else { None };
    let (mut w, mut h) = if let Some((w, h)) = explicit {
        (finite_px(w)?, finite_px(h)?)
    } else {
        let mut scale = n(f, "scale", 100.0) / 100.0;
        if !scale.is_finite() || scale <= 0.0 {
            return Err("export scale must be a positive number".into());
        }
        if let Some(m) = max_side {
            let long = src_w.max(src_h) * scale;
            if long > f64::from(m) {
                scale *= f64::from(m) / long;
            }
        }
        return Ok(scaled_size(src_w, src_h, scale));
    };
    if let Some(m) = max_side {
        let long = w.max(h);
        if long > f64::from(m) && long > 0.0 {
            (w, h) = scaled_size(w, h, f64::from(m) / long);
        }
    }
    Ok((w, h))
}

/// Export As already supports lossy WebP; reuse the Quick Export defaults when
/// choosing that format so both flows expose the same quality and lossless options.
fn set_format_defaults(f: &mut Map<String, Value>, fmt: &str, prefs: &photocraft_engine::prefs::Export) {
    f.insert("format".into(), json!(fmt));
    match fmt {
        "jpg" => {
            f.insert("quality".into(), json!(prefs.jpeg_quality));
        }
        "webp" => {
            f.insert("quality".into(), json!(prefs.webp_quality));
            f.insert("lossless".into(), json!(prefs.webp_lossless));
        }
        _ => {}
    }
}

fn s_fmt(f: &Map<String, Value>) -> String {
    let v = s(f, "format");
    if v.is_empty() { "png".into() } else { v }
}

fn lossless(f: &Map<String, Value>) -> bool {
    f.get("lossless").and_then(Value::as_bool).unwrap_or(false)
}

/// TGA bits per pixel: `"24"` or `"32"`; `"auto"` (the default) is 32 with an alpha channel or
/// transparency, else 24, as Export As wrote before it offered the choice.
fn tga_bits(f: &Map<String, Value>) -> Option<photocraft_io::TgaBits> {
    s(f, "tgaBits").parse().ok().and_then(photocraft_io::TgaBits::from_bits)
}

fn settings(f: &Map<String, Value>) -> ExportSettings {
    let fmt = s_fmt(f);
    let quality = n(f, "quality", 85.0).clamp(1.0, 100.0) as u8;
    let metadata = s(f, "metadata");
    ExportSettings {
        jpeg_quality: (fmt == "jpg").then_some(quality),
        // Photoshop's 1-7 Export As presets measured 4:2:0 at 1-4 and 4:4:4 at 5-7.
        // An exact mapping to 1-100 is unestablished; reuse PhotoCraft's Save for Web cutoff.
        jpeg_chroma_subsampling: fmt == "jpg" && quality <= 50,
        webp_lossless: fmt != "webp" || lossless(f),
        webp_quality: (fmt == "webp" && !lossless(f)).then_some(quality),
        xmp_all: metadata == "all",
        tga_bits: if fmt == "tga" { tga_bits(f) } else { None },
        embed_icc: f.get("embedProfile").and_then(Value::as_bool).unwrap_or(true),
        // Metadata: None drops EXIF and resolution as well as XMP. A missing key keeps them,
        // which is what Export As wrote before the choice existed.
        embed_metadata: metadata != "none",
        // Export As's JPGs are progressive (SOF2) in the reference application, measured at its
        // default quality; the scan layout is one setting for the whole dialog.
        jpeg_format: photocraft_codecs::JpegFormat::Progressive,
        ..Default::default()
    }
}

/// The preview and size estimate share a single reduced document. Resizing every layer twice is
/// especially expensive for layered PSDs, even when the canvas itself is small.
fn preview_proxy(doc: &Document, f: &Map<String, Value>, source_profile: &Profile) -> Result<Document, String> {
    export_document(doc, f, Some(if s_fmt(f) == "ico" { 256 } else { 512 }), source_profile)
}

fn scaled_estimate(bytes: usize, doc: &Document, proxy: &Document, f: &Map<String, Value>) -> u64 {
    // The pixels the export writes: exact pixels only in pixel mode, else this source scaled (a
    // layer of a multi-layer export keeps the size fields of whichever layer set them).
    let full = match export_pixels(f64::from(doc.size.width), f64::from(doc.size.height), f, None) {
        Ok((w, h)) => w * h,
        Err(_) => {
            let scale = n(f, "scale", 100.0) / 100.0;
            doc.size.width as f64 * scale * doc.size.height as f64 * scale
        }
    };
    let small = (proxy.size.width as f64 * proxy.size.height as f64).max(1.0);
    (bytes as f64 * full / small) as u64
}

/// Estimated size (bytes) from the already prepared proxy encode, scaled by pixel count.
fn estimate(app: &PhotocraftApp, doc: &Document, proxy: &Document, f: &Map<String, Value>) -> Option<u64> {
    let export = app.services.export.as_ref()?;
    let (bytes, _) = export(proxy, &format!("estimate.{}", s_fmt(f)), &settings(f)).ok()?;
    Some(scaled_estimate(bytes.len(), doc, proxy, f))
}

struct PreviewPixels {
    estimate: Option<u64>,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    source_width: u32,
    source_height: u32,
}

fn preview_pixels(proxy: &Document, source: &Document, estimate: Option<u64>) -> PreviewPixels {
    let img = photocraft_compose::thumbnail(proxy, 360);
    PreviewPixels {
        estimate,
        width: img.width as usize,
        height: img.height as usize,
        rgba: img.pixels,
        source_width: source.size.width,
        source_height: source.size.height,
    }
}

fn preview_sync(app: &PhotocraftApp, doc: &Document, f: &Map<String, Value>, source_profile: &Profile) -> Result<PreviewPixels, String> {
    let proxy = preview_proxy(doc, f, source_profile)?;
    Ok(preview_pixels(&proxy, doc, estimate(app, doc, &proxy, f)))
}

#[derive(Clone)]
struct CachedPreview {
    signature: String,
    estimate: Option<u64>,
    texture: Option<Arc<egui::TextureHandle>>,
    source_width: u32,
    source_height: u32,
}

/// The preview texture's filter: a small export is magnified to fill the preview, and with
/// Nearest Neighbor that magnification keeps hard pixel edges too.
fn preview_filter(f: &Map<String, Value>) -> egui::TextureOptions {
    if nearest(f) { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR }
}

fn cache_preview(ui: &mut egui::Ui, key: egui::Id, signature: String, result: Result<PreviewPixels, String>, filter: egui::TextureOptions) -> CachedPreview {
    let preview = match result {
        Ok(pixels) => {
            let image = egui::ColorImage::from_rgba_unmultiplied([pixels.width, pixels.height], &pixels.rgba);
            let texture = Arc::new(ui.ctx().load_texture("export-preview", image, filter));
            CachedPreview {
                signature,
                estimate: pixels.estimate,
                texture: Some(texture),
                source_width: pixels.source_width,
                source_height: pixels.source_height,
            }
        }
        Err(error) => {
            log::warn!("Export As preview failed: {error}");
            CachedPreview { signature, estimate: None, texture: None, source_width: 0, source_height: 0 }
        }
    };
    ui.data_mut(|d| d.insert_temp(key, preview.clone()));
    preview
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct PendingPreview {
    key: egui::Id,
    signature: String,
    result: Arc<Mutex<Option<Result<PreviewPixels, String>>>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn background_preview_needed(doc: &Document) -> bool {
    doc.walk().len() > 32 || doc.size.area() > 16_000_000
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn poll_or_start_preview(
    ui: &mut egui::Ui,
    key: egui::Id,
    signature: &str,
    doc: Arc<Document>,
    fields: &Map<String, Value>,
    source_profile: Arc<Profile>,
) -> Option<Result<PreviewPixels, String>> {
    poll_or_start_preview_for(ui, key, signature, doc, fields.get("__layer").and_then(Value::as_u64), fields, source_profile)
}

#[cfg(not(target_arch = "wasm32"))]
fn poll_or_start_preview_for(
    ui: &mut egui::Ui,
    key: egui::Id,
    signature: &str,
    doc: Arc<Document>,
    layer_id: Option<u64>,
    fields: &Map<String, Value>,
    source_profile: Arc<Profile>,
) -> Option<Result<PreviewPixels, String>> {
    let pending_key = egui::Id::unique(("export-preview-pending", doc.id.0, layer_id));
    let pending: Option<PendingPreview> = ui.data(|d| d.get_temp(pending_key));
    if let Some(pending) = pending {
        let result = pending.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()?;
        ui.data_mut(|d| d.remove::<PendingPreview>(pending_key));
        if pending.key == key && pending.signature == signature {
            return Some(result);
        }
    }

    let result = Arc::new(Mutex::new(None));
    let shared = result.clone();
    let ctx = ui.ctx().clone();
    let fields = fields.clone();
    let started = std::thread::Builder::new().name("export-preview".into()).spawn(move || {
        let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let source = match layer_id {
                Some(id) => photocraft_engine::layer_menu_cmds::layer_document(&doc, photocraft_doc::LayerId(id)).map(Arc::new).map_err(|e| e.to_string())?,
                None => doc,
            };
            let proxy = preview_proxy(&source, &fields, &source_profile)?;
            let estimate = estimate_native(&source, &proxy, &fields);
            Ok::<_, String>(preview_pixels(&proxy, &source, estimate))
        }))
        .unwrap_or_else(|_| Err("preview worker panicked".into()));
        *shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(prepared);
        ctx.request_repaint();
    });
    match started {
        Ok(_) => {
            ui.data_mut(|d| d.insert_temp(pending_key, PendingPreview { key, signature: signature.to_string(), result }));
            None
        }
        Err(error) => Some(Err(format!("could not start preview worker: {error}"))),
    }
}

/// The preview cache key and the settings signature a cached preview (or exact size) is for.
fn preview_key(app: &PhotocraftApp, doc: &Document, layer_id: Option<u64>, f: &Map<String, Value>) -> (egui::Id, String) {
    let rev = app.session.active().map_or(0, |s| s.revision);
    let key = egui::Id::unique(("export-preview", doc.id.0, rev, layer_id));
    let sig = format!(
        "{:?}{}{}{}{}{}{}{}{}{}{}{}{}{}",
        layer_id,
        s_fmt(f),
        n(f, "quality", 85.0),
        lossless(f),
        f.get("transparency").map(|v| v.to_string()).unwrap_or_default(),
        n(f, "scale", 100.0),
        n(f, "width", 0.0),
        n(f, "height", 0.0),
        s(f, "metadata"),
        s(f, "tgaBits"),
        s(f, "profile"),
        f.get("embedProfile").and_then(Value::as_bool).unwrap_or(true),
        s(f, "sizing"),
        s(f, "resample")
    );
    let sig = format!("{sig}:{}", effective_source_profile(app, doc).content_hash());
    (key, sig)
}

fn get_layer_preview(app: &PhotocraftApp, ui: &mut egui::Ui, doc: &Document, layer_id: Option<u64>, f: &Map<String, Value>) -> Option<CachedPreview> {
    let (key, sig) = preview_key(app, doc, layer_id, f);
    let source_profile = effective_source_profile(app, doc);
    let cached: Option<CachedPreview> = ui.data(|d| d.get_temp(key));
    if let Some(cached) = cached.filter(|c| c.signature == sig) {
        return Some(cached);
    }

    #[cfg(not(target_arch = "wasm32"))]
    let result = if background_preview_needed(doc) {
        poll_or_start_preview_for(ui, key, &sig, Arc::new(doc.clone()), layer_id, f, source_profile.clone())
    } else {
        let source = match layer_id {
            Some(id) => {
                photocraft_engine::layer_menu_cmds::layer_document(doc, photocraft_doc::LayerId(id)).ok().map(Arc::new).unwrap_or_else(|| Arc::new(doc.clone()))
            }
            None => Arc::new(doc.clone()),
        };
        Some(preview_sync(app, &source, f, &source_profile))
    };

    #[cfg(target_arch = "wasm32")]
    let result = {
        let source = match layer_id {
            Some(id) => {
                photocraft_engine::layer_menu_cmds::layer_document(doc, photocraft_doc::LayerId(id)).ok().map(Arc::new).unwrap_or_else(|| Arc::new(doc.clone()))
            }
            None => Arc::new(doc.clone()),
        };
        Some(preview_sync(app, &source, f, &source_profile))
    };

    let filter = preview_filter(f);
    result.map(|r| cache_preview(ui, key, sig, r, filter))
}

/// The native exporter uses this same IO encoder. Keep the entire estimate off the UI thread.
#[cfg(not(target_arch = "wasm32"))]
fn estimate_native(doc: &Document, proxy: &Document, f: &Map<String, Value>) -> Option<u64> {
    let bytes = photocraft_io::export(proxy, &format!("estimate.{}", s_fmt(f)), &settings(f).io_options()).ok()?.bytes;
    Some(scaled_estimate(bytes.len(), doc, proxy, f))
}

/// Exports up to this many pixels get an exact size: the full image encoded as Export will
/// write it, as Photoshop's Export As reports (#6595). Larger ones keep the proxy estimate, which
/// reads low for detailed images (a downscaled proxy compresses better).
#[cfg(not(target_arch = "wasm32"))]
const EXACT_ESTIMATE_PX: f64 = 40_000_000.0;

/// The exported file's size in bytes, from encoding the full export, or `None` when it is too
/// large to encode for an estimate or can't be encoded.
#[cfg(not(target_arch = "wasm32"))]
fn exact_estimate(doc: &Document, f: &Map<String, Value>, source_profile: &Profile) -> Option<u64> {
    // The size `export_document` will make: exact pixels only in pixel mode, else the scale.
    let (w, h) = export_pixels(f64::from(doc.size.width), f64::from(doc.size.height), f, None).ok()?;
    let px = w * h;
    if !px.is_finite() || px > EXACT_ESTIMATE_PX {
        return None;
    }
    let full = export_document(doc, f, None, source_profile).ok()?;
    let bytes = photocraft_io::export(&full, &format!("estimate.{}", s_fmt(f)), &settings(f).io_options()).ok()?.bytes;
    u64::try_from(bytes.len()).ok()
}

/// The exact size for `signature`, worked out off the UI thread: `None` until it is ready (the
/// proxy estimate shows meanwhile), then `Some(None)` when there is no exact size.
#[cfg(not(target_arch = "wasm32"))]
fn poll_or_start_exact_estimate(
    ui: &mut egui::Ui,
    key: egui::Id,
    signature: &str,
    doc: Arc<Document>,
    fields: &Map<String, Value>,
    source_profile: Arc<Profile>,
) -> Option<Option<u64>> {
    type Done = Arc<Mutex<Option<Option<u64>>>>;
    let done_key = key.with("exact-estimate");
    if let Some((sig, size)) = ui.data(|d| d.get_temp::<(String, Option<u64>)>(done_key))
        && sig == signature
    {
        return Some(size);
    }
    let pending_key = key.with("exact-estimate-pending");
    if let Some((sig, result)) = ui.data(|d| d.get_temp::<(String, Done)>(pending_key)) {
        if sig == signature {
            let size = result.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()?;
            ui.data_mut(|d| {
                d.remove::<(String, Done)>(pending_key);
                d.insert_temp(done_key, (sig, size));
            });
            return Some(size);
        }
        // Settings changed meanwhile: that worker's answer is for other settings.
        if result.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return None;
        }
    }
    let result: Done = Arc::new(Mutex::new(None));
    let shared = result.clone();
    let ctx = ui.ctx().clone();
    let fields = fields.clone();
    let started = std::thread::Builder::new().name("export-estimate".into()).spawn(move || {
        let size = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let source = source_document_from(doc.clone(), &fields).unwrap_or(doc);
            exact_estimate(&source, &fields, &source_profile)
        }))
        .unwrap_or(None);
        *shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(size);
        ctx.request_repaint();
    });
    if started.is_ok() {
        ui.data_mut(|d| d.insert_temp(pending_key, (signature.to_string(), result)));
        None
    } else {
        Some(None)
    }
}

fn write_size(f: &mut Map<String, Value>, size: ExportSize, sizing: &str) {
    f.insert("width".into(), json!(size.width));
    f.insert("height".into(), json!(size.height));
    f.insert("scale".into(), json!(size.scale));
    f.insert("sizing".into(), json!(sizing));
}

/// Scale, width and height. A scale edit sets both sides; a side edit sets exact pixels and, when
/// the link is on, the other side. The widget is compared with the value it was given so a field
/// that only clamps an out-of-range scale does not overwrite an exact pixel size.
fn size_fields(ui: &mut egui::Ui, f: &mut Map<String, Value>, src_w: f64, src_h: f64) {
    // Photoshop's order: Width, Height, then Scale. Each field compares what it shows with what
    // is stored, so an edit to one updates the others on the same frame without a second edit.
    let lock = f.get("lockAspect").and_then(Value::as_bool).unwrap_or(true);
    let stored_w = n(f, "width", src_w.max(1.0));
    let mut width = stored_w.clamp(1.0, MAX_PX) as f32;
    setting_row(ui, tl!("Width"), |ui| {
        crate::widgets::value_field(ui, &mut width, 1.0..=MAX_PX as f32, "px", FIELD_W).accessible_name(tl!("Width"));
    });
    let width_r = f64::from(width).round();
    if (width_r - stored_w.round()).abs() > 0.01
        && let Ok(size) = resize_from_side(src_w, src_h, width_r, n(f, "height", src_h.max(1.0)), lock, true)
    {
        write_size(f, size, "pixels");
    }
    let stored_h = n(f, "height", src_h.max(1.0));
    let mut height = stored_h.clamp(1.0, MAX_PX) as f32;
    setting_row(ui, tl!("Height"), |ui| {
        crate::widgets::value_field(ui, &mut height, 1.0..=MAX_PX as f32, "px", FIELD_W).accessible_name(tl!("Height"));
    });
    let height_r = f64::from(height).round();
    if (height_r - stored_h.round()).abs() > 0.01
        && let Ok(size) = resize_from_side(src_w, src_h, n(f, "width", src_w.max(1.0)), height_r, lock, false)
    {
        write_size(f, size, "pixels");
    }
    let stored = n(f, "scale", 100.0);
    let passed = stored.clamp(1.0, 1000.0).round();
    let mut sc = passed as f32;
    setting_row(ui, tl!("Scale"), |ui| {
        crate::widgets::value_field(ui, &mut sc, 1.0..=1000.0, "%", FIELD_W).accessible_name(tl!("Scale"));
    });
    let sc_r = f64::from(sc).round().clamp(1.0, 1000.0);
    if (sc_r - passed).abs() > 0.01
        && let Ok(size) = resize_from_scale(src_w, src_h, sc_r)
    {
        write_size(f, size, "scale");
    }
    let mut linked = lock;
    if crate::widgets::checkbox(ui, &mut linked, tl!("Constrain proportions")).changed() {
        f.insert("lockAspect".into(), json!(linked));
        if linked && let Ok(size) = resize_from_side(src_w, src_h, n(f, "width", src_w.max(1.0)), n(f, "height", src_h.max(1.0)), true, true) {
            write_size(f, size, "pixels");
        }
    }
}

/// Export As › Image Size › Resample, with Photoshop's choices (only the exported copy is
/// resampled; the document keeps its pixels).
fn resample_field(ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    setting_row(ui, tl!("Resample"), |ui| {
        let mut method = resample_method(f, None).unwrap_or(DEFAULT_RESAMPLE).to_string();
        let opts: Vec<(String, &str)> = RESAMPLE.iter().map(|(k, label)| ((*k).to_string(), resample_label(label))).collect();
        if crate::widgets::dropdown(ui, "export-resample", tl!("Resample"), &mut method, &opts, DROPDOWN_W) {
            f.insert("resample".into(), json!(method));
        }
    });
}

/// Width of the settings' label column, whose labels are right-aligned as in Photoshop.
const LABEL_W: f32 = 70.0;
/// Width of a number field in the settings.
const FIELD_W: f32 = 90.0;
/// Width of a dropdown in the settings.
const DROPDOWN_W: f32 = 140.0;

/// One settings row: `label` right-aligned in the label column, then the control.
fn setting_row<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        let h = ui.spacing().interact_size.y;
        ui.allocate_ui_with_layout(egui::vec2(LABEL_W, h), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.add(egui::Label::new(egui::RichText::new(label).color(t.text_dim)).selectable(false).truncate());
        });
        add(ui)
    })
    .inner
}

/// A titled, outlined group of settings, as Photoshop's Export As boxes File Settings, Image Size,
/// Metadata and Color Space.
fn setting_group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::new().stroke(egui::Stroke::new(1.0, t.separator)).corner_radius(3).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new(title).font(crate::theme::semibold(12.0)).color(t.text));
        ui.add_space(2.0);
        add(ui);
    });
    ui.add_space(6.0);
}

/// The translated label of a [`RESAMPLE`] choice (literal `tl!`s, so the catalogue check sees them).
fn resample_label(label: &str) -> &'static str {
    match label {
        "Bicubic" => tl!("Bicubic"),
        "Bicubic Smoother" => tl!("Bicubic Smoother"),
        "Bicubic Sharper" => tl!("Bicubic Sharper"),
        "Bilinear" => tl!("Bilinear"),
        "Nearest Neighbor" => tl!("Nearest Neighbor"),
        _ => tl!("Bicubic Automatic"),
    }
}

fn apply_preset(f: &mut Map<String, Value>, settings: &photocraft_engine::export_preset_cmds::ExportPresetSettings, src_w: f64, src_h: f64) {
    f.insert("format".into(), json!(settings.format));
    f.insert("quality".into(), json!(settings.quality));
    f.insert("lossless".into(), json!(settings.lossless));
    f.insert("transparency".into(), json!(settings.transparency));
    f.insert("scale".into(), json!(settings.scale));
    f.insert("lockAspect".into(), json!(settings.lock_aspect));
    f.insert("sizing".into(), json!(settings.sizing));
    f.insert("metadata".into(), json!(settings.metadata));
    f.insert("profile".into(), json!(settings.profile));
    f.insert("embedProfile".into(), json!(settings.embed_profile));
    f.insert("tgaBits".into(), json!(settings.tga_bits));
    f.insert("resample".into(), json!(settings.resample));
    if settings.sizing == "pixels" {
        f.insert("width".into(), json!(settings.width));
        f.insert("height".into(), json!(settings.height));
    } else if let Ok(size) = resize_from_scale(src_w, src_h, settings.scale) {
        f.insert("width".into(), json!(size.width));
        f.insert("height".into(), json!(size.height));
        f.insert("scale".into(), json!(size.scale));
    }
}

fn preset_settings(f: &Map<String, Value>) -> Value {
    let metadata = s(f, "metadata");
    let metadata = if ["none", "exif", "all"].contains(&metadata.as_str()) { metadata } else { "none".into() };
    let bits = s(f, "tgaBits");
    let bits = if ["auto", "24", "32"].contains(&bits.as_str()) { bits } else { "auto".into() };
    let scale = n(f, "scale", 100.0);
    let scale = if scale.is_finite() { scale.clamp(1.0, 1000.0) } else { 100.0 };
    json!({
        "format": s_fmt(f),
        "quality": n(f, "quality", 85.0).clamp(1.0, 100.0).round(),
        "lossless": lossless(f),
        "transparency": f.get("transparency").and_then(Value::as_bool).unwrap_or(true),
        "scale": scale,
        "width": n(f, "width", 1.0).clamp(1.0, MAX_PX).round(),
        "height": n(f, "height", 1.0).clamp(1.0, MAX_PX).round(),
        "lockAspect": f.get("lockAspect").and_then(Value::as_bool).unwrap_or(true),
        "sizing": if s(f, "sizing") == "pixels" { "pixels" } else { "scale" },
        "metadata": metadata,
        "profile": if s(f, "profile") == "srgb" { "srgb" } else { "document" },
        "embedProfile": f.get("embedProfile").and_then(Value::as_bool).unwrap_or(true),
        "tgaBits": bits,
        "resample": resample_method(f, None).unwrap_or(DEFAULT_RESAMPLE),
    })
}

fn preset_fields(app: &mut PhotocraftApp, ui: &mut egui::Ui, f: &mut Map<String, Value>, src_w: f64, src_h: f64) {
    let t = Tokens::get(ui.ctx());
    ui.add_space(8.0);
    let names: Vec<String> = app.session.presets.export_presets.iter().map(|p| p.name.clone()).collect();
    if !names.is_empty() {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Preset")).color(t.text_dim));
            let mut selected = s(f, "__preset");
            let mut opts = Vec::with_capacity(names.len() + 1);
            opts.push(("".to_string(), "—"));
            for name in &names {
                opts.push((name.clone(), name.as_str()));
            }
            if crate::widgets::dropdown(ui, "export-preset", tl!("Preset"), &mut selected, &opts, 130.0) {
                f.insert("__preset".into(), json!(selected));
                if let Some(preset) = app.session.presets.export_presets.iter().find(|p| p.name == s(f, "__preset")).cloned() {
                    apply_preset(f, &preset.settings, src_w, src_h);
                }
            }
        });
        if !s(f, "__preset").is_empty() && crate::widgets::secondary_button(ui, tl!("Delete"), 84.0).clicked() {
            let name = s(f, "__preset");
            match app.run("file.export.presets.delete", json!({"name": name})) {
                Ok(_) => {
                    f.remove("__preset");
                    f.remove("__presetError");
                }
                Err(e) => {
                    f.insert("__presetError".into(), json!(e));
                }
            }
        }
    }
    if f.get("__savingPreset").and_then(Value::as_bool) != Some(true) {
        if crate::widgets::secondary_button(ui, tl!("Save Preset…"), 160.0).clicked() {
            f.insert("__savingPreset".into(), json!(true));
            f.remove("__presetError");
        }
    } else {
        let enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let label = ui.label(tl!("Preset Name"));
        let mut name = s(f, "__presetName");
        ui.add(egui::TextEdit::singleline(&mut name).id_salt("export-preset-name").desired_width(160.0).char_limit(255)).labelled_by(label.id);
        f.insert("__presetName".into(), json!(name));
        ui.horizontal(|ui| {
            if crate::widgets::secondary_button(ui, tl!("Save"), 70.0).clicked() || enter {
                match app.run("file.export.presets.save", json!({"name": name, "settings": preset_settings(f)})) {
                    Ok(v) => {
                        if let Some(saved) = v.get("preset").and_then(|p| p.get("name")).and_then(Value::as_str) {
                            f.insert("__preset".into(), json!(saved));
                        }
                        f.remove("__savingPreset");
                        f.remove("__presetName");
                        f.remove("__presetError");
                    }
                    Err(e) => {
                        f.insert("__presetError".into(), json!(e));
                    }
                }
            }
            if crate::widgets::secondary_button(ui, tl!("Cancel"), 70.0).clicked() {
                f.remove("__savingPreset");
                f.remove("__presetError");
            }
        });
    }
    if let Some(error) = f.get("__presetError").and_then(Value::as_str) {
        ui.add(egui::Label::new(error).wrap());
    }
}

/// Width of the File Settings panel.
const SETTINGS_W: f32 = 268.0;

/// Memory key of the File Settings panel's width as last drawn beside the multi-layer preview.
fn settings_width_key() -> egui::Id {
    egui::Id::unique("export-settings-width")
}

fn settings_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui, f: &mut Map<String, Value>, doc: &Document) {
    let t = Tokens::get(ui.ctx());
    ui.vertical(|ui| {
        ui.set_width(SETTINGS_W);
        // Scale All's sizes (1x, 2x … with a suffix each, `confirm_sizes`) for a document or one
        // layer. Several layers have the list's own Scale All percent instead (`multi_layer_list`).
        if !f.contains_key("__layers") {
            scale_all_fields(ui, f);
        }
        setting_group(ui, tl!("File Settings"), |ui| {
            setting_row(ui, tl!("Format"), |ui| {
                let mut fmt = s_fmt(f);
                let opts: Vec<(String, &str)> = FORMATS.iter().map(|(k, l)| (k.to_string(), *l)).collect();
                if crate::widgets::dropdown(ui, "export-format", tl!("Format"), &mut fmt, &opts, DROPDOWN_W) {
                    set_format_defaults(f, &fmt, &app.session.prefs().export);
                }
            });
            let fmt = s_fmt(f);
            if fmt == "webp" {
                let mut ll = lossless(f);
                setting_row(ui, "", |ui| crate::widgets::checkbox(ui, &mut ll, tl!("Lossless")));
                f.insert("lossless".into(), json!(ll));
            }
            if fmt == "jpg" || (fmt == "webp" && !lossless(f)) {
                let mut q = n(f, "quality", 85.0) as f32;
                crate::widgets::slider_row(ui, tl!("Quality"), &mut q, 1.0..=100.0, "%", None);
                f.insert("quality".into(), json!(q.round()));
            }
            if fmt == "tga" {
                setting_row(ui, tl!("Resolution"), |ui| {
                    let mut bits = s(f, "tgaBits");
                    let opts: Vec<(String, &str)> =
                        vec![("auto".into(), tl!("Auto")), ("24".into(), tl!("24 bits/pixel")), ("32".into(), tl!("32 bits/pixel"))];
                    if crate::widgets::dropdown(ui, "export-tga-bits", tl!("Depth"), &mut bits, &opts, DROPDOWN_W) {
                        f.insert("tgaBits".into(), json!(bits));
                    }
                });
            }
            if fmt != "jpg" {
                let mut tr = f.get("transparency").and_then(Value::as_bool).unwrap_or(true);
                setting_row(ui, "", |ui| crate::widgets::checkbox(ui, &mut tr, tl!("Transparency")));
                f.insert("transparency".into(), json!(tr));
            }
        });
        let fmt = s_fmt(f);
        let (bw, bh) = (n(f, "__w", f64::from(doc.size.width)), n(f, "__h", f64::from(doc.size.height)));
        setting_group(ui, tl!("Image Size"), |ui| {
            size_fields(ui, f, bw, bh);
            resample_field(ui, f);
            let (w, h) = (n(f, "width", bw), n(f, "height", bh));
            setting_row(ui, "", |ui| ui.label(egui::RichText::new(format!("{w} × {h} px")).color(t.text_dim).size(11.5)));
            if fmt == "ico" && (w > 256.0 || h > 256.0) {
                ui.label(egui::RichText::new(tl!("ICO is limited to 256 × 256 pixels")).color(t.warning));
            }
        });
        setting_group(ui, tl!("Metadata"), |ui| {
            setting_row(ui, "", |ui| {
                let mut m = s(f, "metadata");
                let opts: Vec<(String, &str)> = vec![("none".into(), tl!("None")), ("exif".into(), tl!("EXIF")), ("all".into(), tl!("All"))];
                if crate::widgets::dropdown(ui, "export-metadata", tl!("Metadata"), &mut m, &opts, DROPDOWN_W) {
                    f.insert("metadata".into(), json!(m));
                }
            });
        });
        setting_group(ui, tl!("Color Space"), |ui| {
            // Photoshop's two checkboxes: Convert to sRGB (else the document's profile is kept)
            // and Embed Color Profile.
            let mut srgb = s(f, "profile") == "srgb";
            if crate::widgets::checkbox(ui, &mut srgb, tl!("Convert to sRGB")).changed() {
                f.insert("profile".into(), json!(if srgb { "srgb" } else { "document" }));
            }
            let mut embed = f.get("embedProfile").and_then(Value::as_bool).unwrap_or(true);
            crate::widgets::checkbox(ui, &mut embed, tl!("Embed Color Profile"));
            f.insert("embedProfile".into(), json!(embed));
        });
        preset_fields(app, ui, f, bw, bh);
    });
}

fn single_preview(app: &PhotocraftApp, ui: &mut egui::Ui, doc: &Arc<Document>, f: &mut Map<String, Value>) {
    let t = Tokens::get(ui.ctx());
    ui.vertical(|ui| {
        let layer = f.get("__layer").and_then(Value::as_u64);
        let preview = get_layer_preview(app, ui, doc, layer, f);
        let side = 300.0;
        let (r, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
        crate::widgets::checker(ui.painter(), r, 8.0);
        if let Some(tex) = preview.as_ref().and_then(|preview| preview.texture.as_ref()) {
            let ts = tex.size_vec2();
            let k = (side / ts.x.max(ts.y)).min(1.0e3);
            let ir = egui::Rect::from_center_size(r.center(), ts * k);
            ui.painter().image(tex.id(), ir, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        } else if preview.is_none() {
            spinner(ui, egui::Rect::from_center_size(r.center(), egui::vec2(24.0, 24.0)));
        } else {
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, tl!("Preview"), egui::FontId::proportional(12.0), t.text_dim);
        }
        ui.painter().rect_stroke(r, 0.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Outside);
        // The exported file's exact size when it is small enough to encode (#6595), else the
        // proxy estimate.
        #[cfg(not(target_arch = "wasm32"))]
        let exact = {
            let (key, sig) = preview_key(app, doc, layer, f);
            poll_or_start_exact_estimate(ui, key, &sig, doc.clone(), f, effective_source_profile(app, doc)).flatten()
        };
        #[cfg(target_arch = "wasm32")]
        let exact: Option<u64> = None;
        let est = exact.or_else(|| preview.as_ref().and_then(|preview| preview.estimate)).map_or("—".to_string(), |b| crate::sizing::human_bytes(b as f64));
        ui.label(egui::RichText::new(format!("{}  ≈ {est}", s_fmt(f).to_uppercase())).color(t.text_dim).size(11.5));
    });
}

/// Adds `widget` centred in `rect` without moving `ui`'s cursor. `ui.put` advances the cursor to
/// the widget's rect, so a widget placed on an already allocated row pulled the next rows up and,
/// being wider than `rect`, a little further left each row.
fn place(ui: &mut egui::Ui, rect: egui::Rect, widget: impl egui::Widget) -> egui::Response {
    ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown))).add(widget)
}

/// Paints a busy spinner in `rect` without adding a widget. A preview's spinner shows only while
/// it renders, so a widget there would come and go with every change: each one takes an id from
/// `ui`, which shifts the ids of everything drawn after it, and the File Settings field being typed
/// in lost its focus after one keystroke (a new Quality started every layer's preview again).
fn spinner(ui: &egui::Ui, rect: egui::Rect) {
    egui::Spinner::new().paint_at(ui, rect);
}

/// Export As for several layers keeps each layer's own settings, as Photoshop's Export As keeps
/// each asset's: `__items` maps a layer id to its [`SETTINGS`]. The dialog's own settings are the
/// ones of the layer being edited (`__layer`), so the settings panel is the single-layer one; what
/// it changes goes to every layer selected in the list ([`ACTIVE`]) once it is drawn
/// ([`sync_items`]). The list's checkboxes (`__selected_layers`) say which layers are exported.
/// The map is made when the dialog is first drawn ([`ensure_items`]): until then (a dialog driven
/// through its fields alone) every layer takes the dialog's settings.
const ITEMS: &str = "__items";
/// The layers selected (highlighted) in the multi-layer list: the ones the preview shows and the
/// settings panel edits. Click selects one, ⌘/Ctrl-click adds or removes one, ⇧-click a range.
const ACTIVE: &str = "__active";

/// Gives each of `layers` without settings of its own the dialog's.
fn ensure_items(f: &mut Map<String, Value>, layers: &[photocraft_doc::LayerId]) {
    let start = settings_of(f);
    let items = f.entry(ITEMS).or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(items) = items else { return };
    for l in layers {
        items.entry(l.0.to_string()).or_insert_with(|| Value::Object(start.clone()));
    }
}

fn id_list(f: &Map<String, Value>, key: &str) -> Vec<u64> {
    f.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default()
}

fn item(f: &Map<String, Value>, id: u64) -> Option<&Map<String, Value>> {
    f.get(ITEMS).and_then(Value::as_object).and_then(|items| items.get(&id.to_string())).and_then(Value::as_object)
}

/// The settings layer `id` is exported with: the dialog's for the layer being edited, else the
/// layer's own over the dialog's (a layer without any, as in a replayed step, takes the dialog's).
fn item_fields(f: &Map<String, Value>, id: u64) -> Map<String, Value> {
    let mut out = settings_of(f);
    if f.get("__layer").and_then(Value::as_u64) != Some(id)
        && let Some(own) = item(f, id)
    {
        for key in SETTINGS {
            if let Some(v) = own.get(key) {
                out.insert(key.into(), v.clone());
            }
        }
    }
    out.insert("__layer".into(), json!(id));
    out
}

/// After the settings panel is drawn: the layer being edited keeps the dialog's settings, and each
/// other selected layer takes the settings that changed (`before` is the dialog's settings before
/// the panel). A size follows each layer's own proportions: in scale mode the percent applies to
/// each layer's size, and exact pixels with Constrain proportions keep each layer's aspect.
fn sync_items(f: &mut Map<String, Value>, before: &Map<String, Value>) {
    let after = settings_of(f);
    let changed: Vec<&str> = SETTINGS.iter().copied().filter(|k| before.get(*k) != after.get(*k)).collect();
    let Some(primary) = f.get("__layer").and_then(Value::as_u64) else { return };
    let active = id_list(f, ACTIVE);
    let Some(Value::Object(items)) = f.get_mut(ITEMS) else { return };
    let mine = items.entry(primary.to_string()).or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(m) = mine {
        for (k, v) in &after {
            m.insert(k.clone(), v.clone());
        }
    }
    if changed.is_empty() {
        return;
    }
    let pixels = s(&after, "sizing") == "pixels";
    let lock = after.get("lockAspect").and_then(Value::as_bool).unwrap_or(true);
    for id in active.into_iter().filter(|id| *id != primary) {
        let Some(Value::Object(m)) = items.get_mut(&id.to_string()) else { continue };
        for key in &changed {
            if matches!(*key, "width" | "height" | "scale") {
                continue;
            }
            if let Some(v) = after.get(*key) {
                m.insert((*key).into(), v.clone());
            }
        }
        if !changed.iter().any(|k| matches!(*k, "width" | "height" | "scale" | "sizing" | "lockAspect")) {
            continue;
        }
        let (sw, sh) = (n(m, "__w", 0.0), n(m, "__h", 0.0));
        let size = if !pixels {
            resize_from_scale(sw.max(1.0), sh.max(1.0), n(&after, "scale", 100.0)).ok()
        } else if lock && sw > 0.0 && sh > 0.0 {
            resize_from_side(sw, sh, n(&after, "width", sw), n(&after, "height", sh), true, true).ok()
        } else {
            Some(ExportSize { width: n(&after, "width", 1.0), height: n(&after, "height", 1.0), scale: n(&after, "scale", 100.0) })
        };
        if let Some(size) = size {
            write_size(m, size, if pixels { "pixels" } else { "scale" });
        }
    }
}

/// A click on layer `id` in the list: `mods` picks how the selection changes (see [`ACTIVE`]),
/// and the layer clicked (or, for a range, the one edited before) is the one edited.
fn select_item(f: &mut Map<String, Value>, layers: &[photocraft_doc::LayerId], id: u64, mods: egui::Modifiers) {
    let primary = f.get("__layer").and_then(Value::as_u64);
    let mut active = id_list(f, ACTIVE);
    let mut edit = id;
    if mods.shift
        && let Some(from) = primary.and_then(|p| layers.iter().position(|l| l.0 == p))
        && let Some(to) = layers.iter().position(|l| l.0 == id)
    {
        let (a, b) = (from.min(to), from.max(to));
        active = layers.get(a..=b).map(|r| r.iter().map(|l| l.0).collect()).unwrap_or_else(|| vec![id]);
        edit = primary.unwrap_or(id);
    } else if mods.command {
        if active.contains(&id) {
            active.retain(|a| *a != id);
            edit = if primary == Some(id) { active.first().copied().unwrap_or(id) } else { primary.unwrap_or(id) };
        } else {
            active.push(id);
        }
    } else {
        active = vec![id];
    }
    if active.is_empty() {
        active.push(edit);
    }
    f.insert(ACTIVE.into(), json!(active));
    edit_item(f, edit);
}

/// Makes `id` the layer being edited: the dialog's settings become its own, and its size fields
/// follow its source size.
fn edit_item(f: &mut Map<String, Value>, id: u64) {
    if f.get("__layer").and_then(Value::as_u64) == Some(id) {
        return;
    }
    let own = item(f, id).cloned();
    if let Some(own) = &own {
        for key in SETTINGS {
            if let Some(v) = own.get(key) {
                f.insert(key.into(), v.clone());
            }
        }
    }
    f.insert("__layer".into(), json!(id));
    let src = own.as_ref().map(|m| (n(m, "__w", 0.0), n(m, "__h", 0.0))).filter(|(w, h)| *w > 0.0 && *h > 0.0);
    if let Some((w, h)) = src {
        f.insert("__w".into(), json!(w));
        f.insert("__h".into(), json!(h));
        if s(f, "sizing") != "pixels"
            && let Ok(size) = resize_from_scale(w, h, n(f, "scale", 100.0))
        {
            f.insert("width".into(), json!(size.width));
            f.insert("height".into(), json!(size.height));
        }
    }
}

/// Remembers layer `id`'s source size (from its preview) for its size fields.
fn note_source(f: &mut Map<String, Value>, id: u64, preview: Option<&CachedPreview>) {
    let Some(p) = preview.filter(|p| p.source_width > 0 && p.source_height > 0) else { return };
    let Some(Value::Object(items)) = f.get_mut(ITEMS) else { return };
    let Some(Value::Object(m)) = items.get_mut(&id.to_string()) else { return };
    if m.get("__w").and_then(Value::as_u64) != Some(u64::from(p.source_width)) || m.get("__h").and_then(Value::as_u64) != Some(u64::from(p.source_height)) {
        m.insert("__w".into(), json!(p.source_width));
        m.insert("__h".into(), json!(p.source_height));
    }
    if f.get("__layer").and_then(Value::as_u64) == Some(id) {
        f.insert("__w".into(), json!(p.source_width));
        f.insert("__h".into(), json!(p.source_height));
    }
}

/// Scale All: every layer's size is this percent of its own.
fn scale_all(f: &mut Map<String, Value>, scale: f64) {
    if let Some(Value::Object(items)) = f.get_mut(ITEMS) {
        for v in items.values_mut() {
            let Value::Object(m) = v else { continue };
            let (w, h) = (n(m, "__w", 1.0), n(m, "__h", 1.0));
            if let Ok(size) = resize_from_scale(w, h, scale) {
                write_size(m, size, "scale");
            }
        }
    }
    let (w, h) = (n(f, "__w", 1.0), n(f, "__h", 1.0));
    if let Ok(size) = resize_from_scale(w, h, scale) {
        write_size(f, size, "scale");
    }
}

/// Width of the multi-layer list.
const LIST_W: f32 = 240.0;
/// Height of a row in the multi-layer list, and the side of its thumbnail.
const ROW_H: f32 = 56.0;
const THUMB: f32 = 44.0;

fn multi_layer_list(app: &PhotocraftApp, ui: &mut egui::Ui, doc: &Document, layers: &[photocraft_doc::LayerId], f: &mut Map<String, Value>, height: f32) {
    let t = Tokens::get(ui.ctx());
    ui.vertical(|ui| {
        ui.set_width(LIST_W);
        setting_group(ui, tl!("Scale All"), |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tl!("Size:")).color(t.text_dim));
                let stored = n(f, "scale", 100.0).clamp(1.0, 1000.0).round();
                let mut scale = stored as f32;
                crate::widgets::value_field(ui, &mut scale, 1.0..=1000.0, "%", 64.0).accessible_name(tl!("Scale All"));
                let scale = f64::from(scale).round().clamp(1.0, 1000.0);
                if (scale - stored).abs() > 0.01 {
                    scale_all(f, scale);
                }
                ui.add_space(4.0);
                ui.label(egui::RichText::new(tl!("Suffix:")).color(t.text_dim));
                let mut suffix = s(f, "__suffix");
                if ui.add(egui::TextEdit::singleline(&mut suffix).desired_width(ui.available_width())).changed() {
                    f.insert("__suffix".into(), json!(suffix));
                }
            });
        });

        let mut checked: Vec<u64> = f
            .get("__selected_layers")
            .and_then(Value::as_array)
            .map_or_else(|| layers.iter().map(|l| l.0).collect(), |a| a.iter().filter_map(Value::as_u64).collect());
        let mut select_all = !layers.is_empty() && layers.iter().all(|l| checked.contains(&l.0));
        if crate::widgets::checkbox(ui, &mut select_all, tl!("Select All")).changed() {
            checked = if select_all { layers.iter().map(|l| l.0).collect() } else { Vec::new() };
            f.insert("__selected_layers".into(), json!(checked));
        }
        crate::widgets::hairline(ui);

        let active = id_list(f, ACTIVE);
        let rows_h = (height - ui.min_rect().height()).max(ROW_H * 2.0);
        egui::ScrollArea::vertical().id_salt("export-layers-scroll").max_height(rows_h).min_scrolled_height(rows_h).auto_shrink([false, false]).show(
            ui,
            |ui| {
                for &layer_id in layers {
                    let Some(layer) = doc.layer(layer_id) else { continue };
                    let fields = item_fields(f, layer_id.0);
                    let preview = get_layer_preview(app, ui, doc, Some(layer_id.0), &fields);
                    note_source(f, layer_id.0, preview.as_ref());
                    let is_active = active.contains(&layer_id.0);

                    let (row, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), egui::Sense::click());
                    if is_active {
                        ui.painter().rect_filled(row, 2.0, t.row_selected);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(row, 2.0, t.hover);
                    }
                    if resp.clicked() {
                        let mods = ui.input(|i| i.modifiers);
                        select_item(f, layers, layer_id.0, mods);
                    }

                    let cb = egui::Rect::from_center_size(egui::pos2(row.left() + 12.0, row.center().y), egui::vec2(16.0, 16.0));
                    let mut on = checked.contains(&layer_id.0);
                    if place(ui, cb, egui::Checkbox::without_text(&mut on)).changed() {
                        if on {
                            checked.push(layer_id.0);
                        } else {
                            checked.retain(|c| *c != layer_id.0);
                        }
                        f.insert("__selected_layers".into(), json!(checked));
                    }

                    let thumb = egui::Rect::from_min_size(egui::pos2(row.left() + 28.0, row.center().y - THUMB / 2.0), egui::vec2(THUMB, THUMB));
                    if let Some(tex) = preview.as_ref().and_then(|p| p.texture.as_ref()) {
                        let ir = fit_rect(thumb, tex.size_vec2());
                        if s_fmt(&fields) != "jpg" {
                            crate::widgets::checker(ui.painter(), ir, 4.0);
                        }
                        ui.painter().image(tex.id(), ir, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                    } else if preview.is_none() {
                        spinner(ui, egui::Rect::from_center_size(thumb.center(), egui::vec2(16.0, 16.0)));
                    }

                    let x = thumb.right() + 10.0;
                    let text_w = (row.right() - x - 6.0).max(10.0);
                    let name = elide(ui, &layer.name, crate::theme::semibold(12.0), t.text, text_w);
                    ui.painter().galley(egui::pos2(x, row.center().y - 16.0), name, t.text);

                    // Photoshop's second line: format, pixel size and file size in columns.
                    let (sw, sh) = preview.as_ref().map_or((0, 0), |p| (p.source_width, p.source_height));
                    let font = egui::FontId::proportional(11.0);
                    let y = row.center().y + 2.0;
                    ui.painter().text(egui::pos2(x, y), egui::Align2::LEFT_TOP, s_fmt(&fields).to_uppercase(), font.clone(), t.text_dim);
                    if sw > 0
                        && sh > 0
                        && let Ok((w, h)) = export_pixels(f64::from(sw), f64::from(sh), &fields, None)
                    {
                        ui.painter().text(egui::pos2(x + 38.0, y), egui::Align2::LEFT_TOP, format!("{w} x {h}"), font.clone(), t.text_dim);
                    }
                    let est = preview.as_ref().and_then(|p| p.estimate).map_or("—".to_string(), |b| crate::sizing::human_bytes(b as f64));
                    ui.painter().text(egui::pos2(row.right() - 6.0, y), egui::Align2::RIGHT_TOP, est, font, t.text_dim);
                }
            },
        );
    });
}

/// `text` cut with an ellipsis to fit `width`.
fn elide(ui: &egui::Ui, text: &str, font: egui::FontId, color: egui::Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

/// `size` scaled to fit `rect`, centred.
fn fit_rect(rect: egui::Rect, size: egui::Vec2) -> egui::Rect {
    let k = (rect.width() / size.x.max(1.0)).min(rect.height() / size.y.max(1.0)).min(1.0e3);
    egui::Rect::from_center_size(rect.center(), size * k)
}

/// The grid that shows `count` previews of `aspect` (width / height) largest in `area`.
fn preview_grid(count: usize, area: egui::Vec2, gap: f32, aspect: f32) -> (usize, usize) {
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 };
    let mut best = (1, count.max(1), 0.0);
    for cols in 1..=count.max(1) {
        let rows = count.div_ceil(cols).max(1);
        let cw = (area.x - gap * (cols - 1) as f32) / cols as f32;
        let ch = (area.y - gap * (rows - 1) as f32) / rows as f32;
        let side = (cw / aspect).min(ch).max(0.0);
        if side > best.2 {
            best = (cols, rows, side);
        }
    }
    (best.0, best.1)
}

/// The previews of the layers selected in the list, side by side and as large as the area allows,
/// as Photoshop's Export As shows the selected assets. Clicking one edits its settings.
fn multi_preview_canvas(
    app: &PhotocraftApp,
    ui: &mut egui::Ui,
    doc: &Document,
    layers: &[photocraft_doc::LayerId],
    f: &mut Map<String, Value>,
    size: egui::Vec2,
) {
    let t = Tokens::get(ui.ctx());
    let (canvas, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(canvas, 2.0, egui::Color32::from_rgb(38, 38, 38));
    ui.painter().rect_stroke(canvas, 2.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);

    let active = id_list(f, ACTIVE);
    let shown: Vec<photocraft_doc::LayerId> = layers.iter().copied().filter(|l| active.contains(&l.0)).collect();
    if shown.is_empty() {
        ui.painter().text(canvas.center(), egui::Align2::CENTER_CENTER, tl!("No items selected"), egui::FontId::proportional(13.0), t.text_dim);
        return;
    }
    let previews: Vec<(photocraft_doc::LayerId, Map<String, Value>, Option<CachedPreview>)> = shown
        .iter()
        .map(|id| {
            let fields = item_fields(f, id.0);
            let preview = get_layer_preview(app, ui, doc, Some(id.0), &fields);
            (*id, fields, preview)
        })
        .collect();
    let aspect =
        previews.iter().find_map(|(_, _, p)| p.as_ref().and_then(|p| p.texture.as_ref()).map(|tex| tex.size_vec2())).map_or(1.0, |s| s.x / s.y.max(1.0));
    let pad = 24.0;
    let gap = 24.0;
    let inner = canvas.shrink(pad);
    let (cols, rows) = preview_grid(previews.len(), inner.size(), gap, aspect);
    let cell =
        egui::vec2((inner.width() - gap * (cols - 1) as f32) / cols as f32, (inner.height() - gap * (rows - 1) as f32) / rows as f32).max(egui::vec2(8.0, 8.0));
    // A last row with fewer previews is centred.
    let primary = f.get("__layer").and_then(Value::as_u64);
    for (idx, (layer_id, fields, preview)) in previews.iter().enumerate() {
        let (col, row) = (idx % cols, idx / cols);
        let in_row = if row + 1 == rows { previews.len() - row * cols } else { cols };
        let row_w = in_row as f32 * cell.x + gap * (in_row.saturating_sub(1)) as f32;
        let x0 = inner.center().x - row_w / 2.0;
        let cell_rect = egui::Rect::from_min_size(egui::pos2(x0 + col as f32 * (cell.x + gap), inner.min.y + row as f32 * (cell.y + gap)), cell);
        let ir = match preview.as_ref().and_then(|p| p.texture.as_ref()) {
            Some(tex) => {
                let ir = fit_rect(cell_rect, tex.size_vec2());
                if s_fmt(fields) != "jpg" {
                    crate::widgets::checker(ui.painter(), ir, 8.0);
                }
                ui.painter().image(tex.id(), ir, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                ir
            }
            None => {
                if preview.is_none() {
                    spinner(ui, egui::Rect::from_center_size(cell_rect.center(), egui::vec2(32.0, 32.0)));
                }
                cell_rect
            }
        };
        if shown.len() > 1 && primary == Some(layer_id.0) {
            ui.painter().rect_stroke(ir, 0.0, egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Outside);
        }
        let resp = ui.interact(ir, ui.scope_id().with(("export-preview-cell", layer_id.0)), egui::Sense::click());
        if resp.clicked() {
            // Edit this one, keeping the others selected.
            edit_item(f, layer_id.0);
        }
    }
}

/// Height kept below the body for the dialog's button row.
const BUTTON_ROW_H: f32 = 52.0;

pub fn body(app: &mut PhotocraftApp, ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let Some(doc) = app.session.active().map(|s| s.doc.clone()) else { return };

    let multi_layers: Option<Vec<photocraft_doc::LayerId>> = f
        .get("__layers")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_u64).map(photocraft_doc::LayerId).collect::<Vec<_>>())
        .filter(|l| l.len() > 1);

    if let Some(layers) = multi_layers {
        // The three columns fill the dialog (a resizable window the user drags): the list and the
        // settings keep their widths, the preview takes the rest.
        let height = (ui.available_height() - BUTTON_ROW_H).max(360.0);
        ui.horizontal_top(|ui| {
            ensure_items(f, &layers);
            multi_layer_list(app, ui, &doc, &layers, f, height);
            ui.add_space(8.0);
            // Only what the settings panel beside it leaves of the row (its width as drawn last
            // frame, plus the gap and item spacing): an overflowing row would grow the dialog.
            let settings_w = ui.ctx().data(|d| d.get_temp::<f32>(settings_width_key())).unwrap_or(SETTINGS_W);
            let reserved = settings_w + 8.0 + 2.0 * ui.spacing().item_spacing.x;
            let width = (ui.available_width() - reserved).max(240.0);
            multi_preview_canvas(app, ui, &doc, &layers, f, egui::vec2(width, height));
            ui.add_space(8.0);
            let before = settings_of(f);
            let settings = ui
                .scope(|ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("export-settings-scroll")
                        .max_height(height)
                        .auto_shrink([true, true])
                        .show(ui, |ui| settings_panel(app, ui, f, &doc));
                })
                .response
                .rect
                .width();
            sync_items(f, &before);
            ui.ctx().data_mut(|d| d.insert_temp(settings_width_key(), settings));
        });
    } else {
        ui.horizontal_top(|ui| {
            settings_panel(app, ui, f, &doc);
            ui.add_space(12.0);
            single_preview(app, ui, &doc, f);
        });
    }
}

/// Export with the dialog's settings: choose a path, render, encode, write.
pub fn confirm(app: &mut PhotocraftApp, f: &Map<String, Value>) -> Result<Value, String> {
    remember(app, f);
    if let Some(layers) = f.get("__layers").and_then(Value::as_array) {
        let all_ids: Vec<_> = layers.iter().filter_map(Value::as_u64).map(photocraft_doc::LayerId).collect();
        let selected_ids: Vec<_> = if let Some(sel) = f.get("__selected_layers").and_then(Value::as_array) {
            let sel_set: std::collections::HashSet<u64> = sel.iter().filter_map(Value::as_u64).collect();
            all_ids.iter().filter(|id| sel_set.contains(&id.0)).copied().collect()
        } else {
            all_ids
        };
        if selected_ids.is_empty() {
            return Err("no layers selected for export".into());
        }
        return confirm_layers(app, f, &selected_ids);
    }
    let doc = source_document(app, f)?;
    let source_profile = effective_source_profile(app, &doc);
    let stem = doc.name.rsplit_once('.').map_or(doc.name.as_str(), |(a, _)| a).to_string();
    // A layer's name may hold characters a file name can't (#14810): `a/b:c*?` suggests
    // `a_b_c__`. Unlike the multi-layer export's `export_name`, boundary spaces and dots stay.
    let stem = if f.get("__layer").and_then(Value::as_u64).is_some() { layer_export_name(&stem) } else { stem };
    let ext = s_fmt(f);
    let rows = scale_rows(f);
    if rows.len() > 1 {
        return confirm_sizes(app, f, doc, source_profile, &stem, rows);
    }
    let suggested = format!("{stem}.{ext}");
    let f = scaled_fields(f, scale_factor(&rows[0].0));
    app.pick_export(&suggested, move |app, path| {
        let r = write_export(app, &doc, &f, &path, &source_profile)?;
        // An action being recorded keeps a whole-document export with its destination and
        // settings (#7207). A layer's export isn't recorded: its layer is this document's.
        if !f.contains_key("__layer") {
            let mut step = settings_of(&f);
            step.insert("path".into(), json!(path));
            let step = Value::Object(step);
            photocraft_engine::actions_cmds::note_automation_step(&mut app.session, COMMAND, &step);
            app.session.journal.push((COMMAND.into(), step));
        }
        Ok(r)
    })
}

/// Why several Scale All rows cannot be exported here, if they cannot: the browser build writes no
/// folder of files (a browser folder handle is not a path), so one size at a time is its limit.
fn batch_unsupported(rows: usize, browser: bool) -> Option<&'static str> {
    (browser && rows > 1).then_some("Exporting several sizes at once needs a folder, which the browser can't write to; export one size at a time")
}

/// The file names a batch writes, `<name><suffix>.<ext>` per row, or an error naming the first one two
/// rows share (suffixes that sanitize alike, or differ only in case, count: a file system may fold them, by upper-casing as Windows does, so `σ` and `ς` are one).
/// Nothing is written then; replacing a file that already exists is unchanged.
fn batch_file_names(stem: &str, ext: &str, rows: &[(String, String)]) -> Result<Vec<String>, String> {
    let names: Vec<String> = rows.iter().map(|(_, suffix)| format!("{stem}{}.{ext}", file_suffix(suffix))).collect();
    for (i, name) in names.iter().enumerate() {
        if names[..i].iter().any(|other| other.to_uppercase() == name.to_uppercase() || other.to_lowercase() == name.to_lowercase()) {
            return Err(format!("Two sizes would write the same file, {name}; give each size its own suffix"));
        }
    }
    Ok(names)
}

/// [`confirm`] with several Scale All rows: a folder choice, then `<name><suffix>.<ext>` there for
/// each row, at the row's size.
fn confirm_sizes(
    app: &mut PhotocraftApp,
    f: &Map<String, Value>,
    doc: Arc<Document>,
    source_profile: Arc<Profile>,
    stem: &str,
    rows: Vec<(String, String)>,
) -> Result<Value, String> {
    // The browser build has no folder to write into: its file dialog answers a folder request with
    // nothing, so a batch would silently do nothing. Say so before asking.
    if let Some(why) = batch_unsupported(rows.len(), cfg!(target_arch = "wasm32")) {
        return Err(why.into());
    }
    let (f, stem) = (f.clone(), export_name(stem));
    let names = batch_file_names(&stem, &s_fmt(&f), &rows)?;
    app.ask_folder(move |app, dir| {
        // Only a folder was chosen, so nothing already there is replaced without asking: any entry at
        // a target path (a file, or a link the writer would follow) stops the whole batch before the
        // first write.
        #[cfg(not(target_arch = "wasm32"))]
        for name in &names {
            let path = std::path::Path::new(&dir).join(name);
            if let Ok(meta) = path.symlink_metadata() {
                let what = if meta.file_type().is_symlink() { "is a link" } else { "already exists" };
                return Err(format!("{} {what}; nothing was written. Choose another folder or change the suffix", path.display()));
            }
        }
        let mut exported = Vec::new();
        for ((size, _), name) in rows.iter().zip(&names) {
            let path = std::path::Path::new(&dir).join(name).to_string_lossy().into_owned();
            exported.push(write_export(app, &doc, &scaled_fields(&f, scale_factor(size)), &path, &source_profile)?);
        }
        let template = "Exported {n} files";
        app.ui.status = crate::i18n::fmt(tl!(template), &[("n", &exported.len().to_string())]);
        app.ui.status_error = false;
        Ok(json!({"exported": exported}))
    })
}

/// Exports `doc` to `path` with the dialog settings `f` (Export As, and its replayed action step).
fn write_export(app: &mut PhotocraftApp, doc: &Document, f: &Map<String, Value>, path: &str, source_profile: &Profile) -> Result<Value, String> {
    let out = export_document(doc, f, None, source_profile)?;
    crate::app::ensure_memory_to_save(&out, path)?;
    let export = app.services.export.as_ref().ok_or("no exporter configured")?;
    let (bytes, warnings) = export(&out, path, &settings(f))?;
    let write = app.services.write.as_mut().ok_or("no writer configured")?;
    write(path, &bytes)?;
    let template = "Exported {path} ({size})";
    app.ui.status = crate::i18n::fmt(tl!(template), &[("path", path), ("size", &crate::sizing::human_bytes(bytes.len() as f64))]);
    app.ui.status_error = false;
    let template = "Exported {path}";
    let what = crate::i18n::fmt(tl!(template), &[("path", &crate::file_open::display_name(path))]);
    crate::notices::io_warnings(app, &what, &warnings);
    Ok(json!({"path": path, "bytes": bytes.len(), "warnings": warnings}))
}

/// Replays a recorded Export As step (#7207): the active document exported to the recorded `path`
/// with the recorded settings, without the dialog. The remembered dialog settings are untouched.
pub(crate) fn replay(app: &mut PhotocraftApp, params: &Value) -> Result<Value, String> {
    let path = params.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).ok_or("Export As needs a `path`")?;
    let f = params.as_object().map(settings_of).unwrap_or_default();
    if let Some(format) = f.get("format").filter(|v| !valid_setting("format", v)) {
        return Err(format!("Export As can't write the format {format}"));
    }
    // A setting out of the dialog's range or of the wrong type is an error, not quietly its
    // default: the step would otherwise write something other than what was recorded.
    if let Some((key, v)) = f.iter().find(|(k, v)| !valid_setting(k, v)) {
        return Err(format!("Export As: `{key}` can't be {v}"));
    }
    let doc = app.session.active().ok_or("no document")?.doc.clone();
    let source_profile = effective_source_profile(app, &doc);
    write_export(app, &doc, &f, path, &source_profile)
}

/// [`confirm`] for several layers or groups: one folder prompt, then each exported with the
/// dialog's settings and named after its layer, as Photoshop's Export As does ([`export_batch`]).
fn confirm_layers(app: &mut PhotocraftApp, f: &Map<String, Value>, ids: &[photocraft_doc::LayerId]) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let source_profile = effective_source_profile(app, &st.doc);
    let stem = st.doc.name.rsplit_once('.').map_or(st.doc.name.as_str(), |(a, _)| a);
    let ext = s_fmt(f);
    let suggested = format!("{}.{ext}", export_name(stem));
    // Each layer with its own settings (see [`ITEMS`]).
    let per: std::collections::HashMap<u64, Map<String, Value>> = ids.iter().map(|id| (id.0, item_fields(f, id.0))).collect();
    let ext_of = |id: photocraft_doc::LayerId| per.get(&id.0).map_or_else(|| ext.clone(), s_fmt);
    let suffix = export_name_suffix(&s(f, "__suffix"));
    let fallback = settings_of(f);
    let per_write = per.clone();
    export_batch(app, ids, ext_of, &suffix, suggested, move |app, id, doc, path| {
        let f = per_write.get(&id.0).unwrap_or(&fallback);
        let out = export_document(doc, f, None, &source_profile)?;
        crate::app::ensure_memory_to_save(&out, path)?;
        let export = app.services.export.as_ref().ok_or("no exporter configured")?;
        let (bytes, warnings) = export(&out, path, &settings(f))?;
        let write = app.services.write.as_mut().ok_or("no writer configured")?;
        write(path, &bytes)?;
        let template = "Exported {path}";
        let what = crate::i18n::fmt(tl!(template), &[("path", &crate::file_open::display_name(path))]);
        crate::notices::io_warnings(app, &what, &warnings);
        Ok(json!({"path": path, "bytes": bytes.len(), "warnings": warnings}))
    })
}

/// File › Export › Quick Export as PNG: the format, quality, metadata, colour space and location
/// from File › Export › Export Preferences (engine `file.export.quickExport`). On the web (no
/// file system) it falls back to a PNG download through the export service.
pub fn quick_export_png(app: &mut PhotocraftApp) -> Result<Value, String> {
    if !cfg!(target_arch = "wasm32") {
        let prefs = app.session.prefs().export.clone();
        let fmt = serde_json::to_value(prefs.quick_export_format).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "png".into());
        let same = serde_json::to_value(prefs.quick_export_location).ok().is_some_and(|v| v == "sameFolder");
        let saved = app.session.active().is_some_and(|d| d.path.is_some());
        // Same Folder writes beside the document's file without asking, except when that would
        // replace the file itself (a document opened from photo.png): then the save dialog asks,
        // so replacing it is the user's choice (#6599).
        if same && saved && !photocraft_engine::web_cmds::quick_export_target_is_own_file(&app.session) {
            return quick_export(app, json!({}));
        }
        let st = app.session.active().ok_or("no document")?;
        let stem = st.doc.name.rsplit_once('.').map_or(st.doc.name.as_str(), |(a, _)| a);
        let (suggested, doc) = (format!("{stem}.{fmt}"), st.doc.id);
        return app.pick_export(&suggested, move |app, path| {
            app.refocus(doc)?;
            quick_export(app, json!({"path": path}))
        });
    }
    let mut f = Map::new();
    f.insert("format".into(), json!("png"));
    f.insert("transparency".into(), json!(true));
    f.insert("scale".into(), json!(100));
    confirm(app, &f)
}

/// Runs Quick Export with `p` (an explicit `path`, or none for the document's folder).
fn quick_export(app: &mut PhotocraftApp, p: Value) -> Result<Value, String> {
    let r = app.run("file.export.quickExport", p)?;
    let template = "Exported {path}";
    app.ui.status = crate::i18n::fmt(tl!(template), &[("path", r["path"].as_str().unwrap_or_default())]);
    Ok(r)
}

#[cfg(test)]
mod srgb_default_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod enter_key_tests;

#[cfg(test)]
mod jpg_progressive_tests;
#[cfg(test)]
mod layer_name_sanitise_tests;

#[cfg(test)]
mod scale_all_tests;

//! WL Tools › Set DPI to 300… and Export Layers To Files (Fast)… dialogs: the PhotoCraft versions
//! of the Photoshop scripts `Set_DPI_to_300.jsx` and "Export Layers To Files (Fast)".
use egui::RichText;
use serde_json::{Map, Value, json};

use crate::{PhotocraftApp, state::DialogKind, theme::Tokens, widgets};

const DPI_MARK: &str = "__wlSetDpi";
pub const DPI_COMMAND: &str = "wl.setDpi";
const EXPORT_MARK: &str = "__wlExportLayers";
pub const EXPORT_COMMAND: &str = "wl.exportLayersToFiles";

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.contains_key(DPI_MARK) || fields.contains_key(EXPORT_MARK)
}

/// Any WL Tools dialog: these and Multi Mockup ([`crate::wl_dialog`]).
pub fn owns_wl(fields: &Map<String, Value>) -> bool {
    owns(fields) || crate::wl_dialog::owns(fields)
}

/// The body of whichever WL Tools dialog `fields` belong to.
pub fn wl_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64) {
    if crate::wl_dialog::owns(fields) {
        crate::wl_dialog::body(app, ui, fields, id);
    } else {
        body(app, ui, fields, id);
    }
}

/// OK needs the folder the command works in.
pub fn can_confirm(f: &Map<String, Value>) -> bool {
    let has = |k: &str| f.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    if f.contains_key(DPI_MARK) {
        has("input")
    } else if f.contains_key(EXPORT_MARK) {
        has("destination")
    } else {
        true
    }
}

pub fn body(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64) {
    if fields.contains_key(DPI_MARK) {
        set_dpi_body(app, ui, fields, id);
    } else {
        export_body(app, ui, fields, id);
    }
}

/// The folder of the active document's file, or empty.
fn document_folder(app: &PhotocraftApp) -> String {
    app.session.active().and_then(|d| d.path.as_deref()).and_then(|p| p.rfind(['/', '\\']).map(|i| p[..i].to_string())).unwrap_or_default()
}

fn browse_folder(app: &mut PhotocraftApp, id: u64, key: &'static str) {
    let r = app.ask_folder(move |app, path| {
        let d = app.ui.dialog_mut(id).ok_or("the dialog was closed")?;
        d.fields.insert(key.into(), json!(path));
        Ok(Value::Null)
    });
    if let Err(e) = r.map(|_| ()).or_else(|e| if e == crate::file_dialog::CANCELLED { Ok(()) } else { Err(e) }) {
        app.ui.status = e;
    }
}

fn folder_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64, key: &'static str, hint: &str) {
    ui.horizontal(|ui| {
        let mut path = fields.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let width = (ui.available_width() - 90.0).max(120.0);
        if ui.add(egui::TextEdit::singleline(&mut path).desired_width(width).hint_text(hint)).changed() {
            fields.insert(key.into(), json!(path));
        }
        if ui.button("Browse…").clicked() {
            browse_folder(app, id, key);
        }
    });
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.0, t.card_border)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).color(t.text_dim).size(11.0));
        add(ui);
    });
    ui.add_space(4.0);
}

fn note(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(RichText::new(text).color(t.text_dim).size(11.0));
}

fn get_bool(f: &Map<String, Value>, key: &str) -> bool {
    f.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn get_str(f: &Map<String, Value>, key: &str) -> String {
    f.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn check(ui: &mut egui::Ui, f: &mut Map<String, Value>, key: &str, label: &str) -> bool {
    let mut on = get_bool(f, key);
    if ui.checkbox(&mut on, label).changed() {
        f.insert(key.into(), json!(on));
    }
    on
}

fn text(ui: &mut egui::Ui, f: &mut Map<String, Value>, key: &str, width: f32) {
    let mut s = get_str(f, key);
    if ui.add(egui::TextEdit::singleline(&mut s).desired_width(width)).changed() {
        f.insert(key.into(), json!(s));
    }
}

fn number(ui: &mut egui::Ui, f: &mut Map<String, Value>, key: &str, range: std::ops::RangeInclusive<f64>, suffix: &str) {
    let mut v = f.get(key).and_then(Value::as_f64).unwrap_or(*range.start());
    if ui.add(egui::DragValue::new(&mut v).range(range).speed(1.0).suffix(suffix)).changed() {
        f.insert(key.into(), json!(v.round()));
    }
}

fn choose(ui: &mut egui::Ui, f: &mut Map<String, Value>, key: &str, options: &[(&str, &str)], width: f32) {
    let mut cur = get_str(f, key);
    let opts: Vec<(String, &str)> = options.iter().map(|(v, l)| (v.to_string(), *l)).collect();
    if widgets::dropdown_literal(ui, &format!("wl-export-{key}"), key, &mut cur, &opts, width) {
        f.insert(key.into(), json!(cur));
    }
}

/// A label then a control, on one row.
fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.add_sized([120.0, 18.0], egui::Label::new(label));
        add(ui);
    });
}

// ---------- Set DPI to 300 ----------

/// Open the Set DPI to 300 dialog. Returns the dialog id.
pub fn open_set_dpi(app: &mut PhotocraftApp) -> u64 {
    let mut f = Map::new();
    f.insert(DPI_MARK.into(), json!(true));
    f.insert("__command".into(), json!(DPI_COMMAND));
    f.insert("__label".into(), json!("Set DPI to 300 (WL Tools)"));
    f.insert("input".into(), json!(""));
    f.insert("resolution".into(), json!(300));
    app.ui.open_dialog(DialogKind::Command, f)
}

fn set_dpi_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64) {
    ui.add_space(4.0);
    note(ui, "Đặt lại DPI cho mọi ảnh JPG, PNG, TIFF trong thư mục, không đổi số pixel (chỉ đổi thông tin độ phân giải).");
    ui.add_space(6.0);
    section(ui, "Thư mục chứa ảnh cần đặt lại DPI", |ui| folder_row(app, ui, fields, id, "input", "Chọn thư mục chứa ảnh"));
    row(ui, "Resolution", |ui| number(ui, fields, "resolution", 1.0..=30_000.0, " ppi"));
    ui.add_space(6.0);
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new("Mỗi file được lưu đè lên chính nó (JPEG ở chất lượng 12). File đã đúng DPI thì giữ nguyên, không lưu lại.").color(t.warning).size(11.0),
    );
    ui.add_space(4.0);
}

// ---------- Export Layers To Files (Fast) ----------

/// The dialog's fields with the script's defaults, then the settings of the last export.
fn export_defaults(app: &PhotocraftApp) -> Map<String, Value> {
    let defaults = json!({
        "destination": document_folder(app),
        "target": "all", "visibleOnly": false, "ignoreLayers": false, "ignorePrefix": "!",
        "naming": "layerName", "useDelimiter": false, "delimiter": "_", "letterCase": "keep", "prefix": "", "suffix": "",
        "overwrite": false, "groupsAsFolders": false, "topGroupsAsFolders": false, "topGroupsAsLayers": false,
        "foreground": false, "background": false, "trim": "none", "padding": 0, "scale": 100,
        "fileType": "png24",
        "png24Transparency": true, "png24Matte": "white", "png24Interlaced": false,
        "png8ColorReduction": "perceptual", "png8Colors": 256, "png8Dither": "none", "png8DitherAmount": 100,
        "png8Transparency": true, "png8Matte": "white", "png8Interlaced": false,
        "jpgQuality": 100, "jpgMatte": "white", "jpgFormat": "baseline",
        "tifCompression": "lzw", "tifTransparency": true, "tgaBits": 32
    });
    let mut f = defaults.as_object().cloned().unwrap_or_default();
    if let Some(Value::Object(last)) = app.session.prefs().dialogs.get(EXPORT_COMMAND) {
        for (k, v) in last {
            // A remembered folder only stands in for an unsaved document's empty one.
            if f.contains_key(k) && (k != "destination" || get_str(&f, "destination").is_empty()) {
                f.insert(k.clone(), v.clone());
            }
        }
    }
    f
}

/// Open the Export Layers To Files (Fast) dialog. Returns the dialog id.
pub fn open_export_layers(app: &mut PhotocraftApp) -> u64 {
    let mut f = export_defaults(app);
    f.insert(EXPORT_MARK.into(), json!(true));
    f.insert("__command".into(), json!(EXPORT_COMMAND));
    f.insert("__label".into(), json!("Export Layers To Files (Fast)"));
    app.ui.open_dialog(DialogKind::Command, f)
}

const MATTES: &[(&str, &str)] = &[("white", "White"), ("black", "Black"), ("gray", "Gray"), ("background", "Background"), ("foreground", "Foreground")];

fn export_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64) {
    ui.add_space(4.0);
    note(ui, "Xuất từng layer (cả layer trong group) ra một file riêng.");
    ui.add_space(6.0);
    // The options scroll inside a window that keeps its title and OK / Cancel on screen: room for
    // the window chrome (as other long dialogs leave) and the note above.
    let room = (ui.ctx().content_rect().height() - 150.0 - 60.0).clamp(160.0, 480.0);
    egui::ScrollArea::vertical().id_salt(("wl-export-layers", id)).max_height(room).show(ui, |ui| {
        ui.set_min_width(760.0);
        section(ui, "Output Destination", |ui| folder_row(app, ui, fields, id, "destination", "Chọn thư mục lưu file"));

        // Two columns, as the script's dialog lays them out.
        ui.columns(2, |cols| {
            let [l, r] = cols else { return };
            section(l, "Export", |ui| {
                ui.horizontal(|ui| {
                    let mut target = get_str(fields, "target");
                    let before = target.clone();
                    ui.radio_value(&mut target, "all".to_string(), "All Layers");
                    ui.radio_value(&mut target, "selected".to_string(), "Selected Layers/Groups");
                    if target != before {
                        fields.insert("target".into(), json!(target));
                    }
                });
                check(ui, fields, "visibleOnly", "Visible Only");
                ui.horizontal(|ui| {
                    let on = check(ui, fields, "ignoreLayers", "Ignore Layers Starting With");
                    ui.add_enabled_ui(on, |ui| text(ui, fields, "ignorePrefix", 40.0));
                });
            });

            section(l, "Filenames", |ui| {
                choose(
                    ui,
                    fields,
                    "naming",
                    &[
                        ("layerName", "Use layer name (strip extension)"),
                        ("layerNameKeepExtension", "Use layer name (keep extension)"),
                        ("groupAndLayerName", "Use layer and parent group names"),
                        ("indexDescending", "Use index descending"),
                        ("indexAscending", "Use index ascending"),
                    ],
                    260.0,
                );
                ui.horizontal(|ui| {
                    let on = check(ui, fields, "useDelimiter", "Use Custom Delimiter");
                    ui.add_enabled_ui(on, |ui| text(ui, fields, "delimiter", 40.0));
                });
                row(ui, "Letter Casing", |ui| choose(ui, fields, "letterCase", &[("keep", "Keep"), ("lower", "Lowercase"), ("upper", "Uppercase")], 120.0));
                row(ui, "Prefix", |ui| text(ui, fields, "prefix", 200.0));
                row(ui, "Suffix", |ui| text(ui, fields, "suffix", 200.0));
                note(ui, "Prefix/Suffix: {i} {ii} {iii} {iiii} số thứ tự, {ln} tên layer, {dn} tên file, {YYYY} {YY} {MM} {M} {DD} {D} {HH} {mm} {ss} {sss} ngày giờ (UTC).");
            });
            section(l, "Modify Layers", |ui| {
                row(ui, "Trim", |ui| {
                    choose(
                        ui,
                        fields,
                        "trim",
                        &[("none", "None"), ("layer", "Each Layer"), ("transparent", "Each Layer (trim transparent)"), ("combined", "Combined")],
                        220.0,
                    )
                });
                row(ui, "Padding", |ui| number(ui, fields, "padding", 0.0..=10_000.0, " px"));
                row(ui, "Scale", |ui| number(ui, fields, "scale", 1.0..=1000.0, " %"));
            });

            section(r, "Output Options", |ui| {
                check(ui, fields, "groupsAsFolders", "Groups as Folders");
                check(ui, fields, "topGroupsAsFolders", "Top Groups as Folders");
                check(ui, fields, "topGroupsAsLayers", "Merge Groups as Layers");
                // Selected layers export over the rest of the document as it is.
                let all = get_str(fields, "target") != "selected";
                ui.add_enabled_ui(all, |ui| {
                    check(ui, fields, "foreground", "Top Layer as Foreground");
                    check(ui, fields, "background", "Bottom Layer as Background");
                });
                check(ui, fields, "overwrite", "Overwrite Existing Files");
            });

            section(r, "Export As", |ui| {
                row(ui, "File Type", |ui| {
                    choose(
                        ui,
                        fields,
                        "fileType",
                        &[("png24", "PNG-24"), ("png8", "PNG-8"), ("jpg", "JPG"), ("tif", "TIFF"), ("pdf", "PDF"), ("tga", "TGA"), ("bmp", "BMP"), ("psd", "PSD")],
                        120.0,
                    )
                });
                format_options(ui, fields);
            });
        });
    });
}

fn format_options(ui: &mut egui::Ui, fields: &mut Map<String, Value>) {
    match get_str(fields, "fileType").as_str() {
        "png24" => {
            let transparency = check(ui, fields, "png24Transparency", "Transparency");
            ui.add_enabled_ui(!transparency, |ui| row(ui, "Matte", |ui| choose(ui, fields, "png24Matte", MATTES, 120.0)));
            check(ui, fields, "png24Interlaced", "Interlaced");
        }
        "png8" => {
            row(ui, "Color Reduction", |ui| {
                choose(
                    ui,
                    fields,
                    "png8ColorReduction",
                    &[
                        ("perceptual", "Perceptual"),
                        ("selective", "Selective"),
                        ("adaptive", "Adaptive"),
                        ("restrictive", "Restrictive (Web)"),
                        ("systemMac", "Mac OS"),
                        ("systemWindows", "Windows"),
                    ],
                    160.0,
                )
            });
            row(ui, "Number of Colors", |ui| number(ui, fields, "png8Colors", 2.0..=256.0, ""));
            row(ui, "Dither", |ui| {
                choose(ui, fields, "png8Dither", &[("none", "None"), ("diffusion", "Diffusion"), ("pattern", "Pattern"), ("noise", "Noise")], 120.0)
            });
            let diffusion = get_str(fields, "png8Dither") == "diffusion";
            ui.add_enabled_ui(diffusion, |ui| row(ui, "Dither Amount", |ui| number(ui, fields, "png8DitherAmount", 0.0..=100.0, " %")));
            let transparency = check(ui, fields, "png8Transparency", "Transparency");
            ui.add_enabled_ui(!transparency, |ui| row(ui, "Matte", |ui| choose(ui, fields, "png8Matte", MATTES, 120.0)));
            check(ui, fields, "png8Interlaced", "Interlaced");
        }
        "jpg" => {
            row(ui, "Quality", |ui| number(ui, fields, "jpgQuality", 0.0..=100.0, ""));
            row(ui, "Matte", |ui| choose(ui, fields, "jpgMatte", MATTES, 120.0));
            row(ui, "Format", |ui| {
                choose(
                    ui,
                    fields,
                    "jpgFormat",
                    &[("baseline", "Baseline (Standard)"), ("optimized", "Baseline Optimized"), ("progressive", "Progressive")],
                    180.0,
                )
            });
        }
        "tif" => {
            row(ui, "Image Compression", |ui| choose(ui, fields, "tifCompression", &[("none", "None"), ("lzw", "LZW"), ("zip", "ZIP")], 120.0));
            check(ui, fields, "tifTransparency", "Transparency");
        }
        "tga" => {
            let mut bits = fields.get("tgaBits").and_then(Value::as_u64).unwrap_or(32);
            row(ui, "Depth", |ui| {
                if widgets::dropdown_literal(ui, "wl-export-tgaBits", "Depth", &mut bits, &[(24, "24 bit"), (32, "32 bit")], 120.0) {
                    fields.insert("tgaBits".into(), json!(bits));
                }
            });
        }
        _ => note(ui, "Ghi một file phẳng (không giữ layer)."),
    }
}

#[cfg(test)]
mod tests;

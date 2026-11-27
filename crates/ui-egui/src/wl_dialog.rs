//! WL Tools › Multi Mockup dialog.
use egui::RichText;
use serde_json::{Map, Value, json};

use crate::{PhotocraftApp, state::DialogKind, theme::Tokens, widgets};

const MARK: &str = "__wlMultiMockup";
pub const COMMAND: &str = "wl.multiMockup";

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.contains_key(MARK)
}

/// Open the Multi Mockup dialog. Returns the dialog id.
pub fn open(app: &mut PhotocraftApp) -> u64 {
    let mut f = Map::new();
    f.insert(MARK.into(), json!(true));
    f.insert("__command".into(), json!(COMMAND));
    f.insert("__label".into(), json!("Multi Mockup (WL Tools)"));
    f.insert("templates".into(), json!(""));
    f.insert("designs".into(), json!(""));
    f.insert("output".into(), json!(""));
    f.insert("quality".into(), json!(60));
    f.insert("format".into(), json!("jpeg"));
    // Design Resize Options, as in the Photoshop script's dialog.
    f.insert("resize".into(), json!(true));
    f.insert("fileType".into(), json!("jpeg"));
    f.insert("keepAspect".into(), json!(true));
    app.ui.open_dialog(DialogKind::Command, f)
}

/// Can confirm only when all 3 folders have been selected.
pub fn can_confirm(f: &Map<String, Value>) -> bool {
    let has = |k: &str| f.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    has("templates") && has("designs") && has("output")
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

/// One numbered, framed step of the dialog: a caption, a path field and a Browse button.
#[derive(Clone, Copy)]
struct Step {
    number: &'static str,
    caption: &'static str,
    key: &'static str,
    hint: &'static str,
}

fn folder_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64, step: &Step) {
    let Step { number, caption, key, hint } = *step;
    let t = Tokens::get(ui.ctx());
    egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.0, t.card_border)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(number).color(t.text_dim).size(11.0));
        ui.label(RichText::new(caption).strong());
        let mut path = fields.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        if ui.add(egui::TextEdit::singleline(&mut path).desired_width(ui.available_width()).hint_text(hint)).changed() {
            fields.insert(key.into(), json!(path));
        }
        if ui.button("Browse…").clicked() {
            browse_folder(app, id, key);
        }
    });
    ui.add_space(4.0);
}

pub fn body(app: &mut PhotocraftApp, ui: &mut egui::Ui, fields: &mut Map<String, Value>, id: u64) {
    let t = Tokens::get(ui.ctx());

    ui.add_space(4.0);
    ui.label(RichText::new("Tự động duyệt file PSD Mockup, thay thế Smart Object và xuất ảnh hoàn thiện.").color(t.text_dim).size(12.0));
    ui.add_space(8.0);

    const STEPS: [Step; 3] = [
        Step { number: "1", caption: "Đường dẫn Folder PSD Template", key: "templates", hint: "Chọn thư mục chứa file .psd" },
        Step { number: "2", caption: "Đường dẫn Folder Export", key: "output", hint: "Chọn thư mục lưu ảnh xuất" },
        Step { number: "3", caption: "Đường dẫn Folder PNG Design", key: "designs", hint: "Chọn thư mục chứa file .png, .jpg" },
    ];
    for step in &STEPS {
        folder_row(app, ui, fields, id, step);
    }

    egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.0, t.card_border)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Design Resize Options").color(t.text_dim).size(11.0));

        let mut resize = fields.get("resize").and_then(Value::as_bool).unwrap_or(true);
        if ui.checkbox(&mut resize, "Resize the design files").changed() {
            fields.insert("resize".into(), json!(resize));
        }

        // The two lists only apply while the design is resized.
        ui.add_enabled_ui(resize, |ui| {
            ui.add_space(4.0);
            ui.label("File Type");
            let mut file_type = fields.get("fileType").and_then(Value::as_str).unwrap_or("jpeg").to_string();
            let types = [("jpeg".to_string(), "JPEG"), ("png".to_string(), "PNG")];
            if widgets::dropdown_literal(ui, "wl-mockup-file-type", "File Type", &mut file_type, &types, 100.0) {
                fields.insert("fileType".into(), json!(file_type));
            }

            ui.add_space(4.0);
            ui.label("Keep Aspect Ratio");
            let mut keep = fields.get("keepAspect").and_then(Value::as_bool).unwrap_or(true);
            let yes_no = [(true, "Yes"), (false, "No")];
            if widgets::dropdown_literal(ui, "wl-mockup-keep-aspect", "Keep Aspect Ratio", &mut keep, &yes_no, 100.0) {
                fields.insert("keepAspect".into(), json!(keep));
            }
        });
        if fields.get("fileType").and_then(Value::as_str) == Some("jpeg") && resize {
            ui.label(
                RichText::new("JPEG không có nền trong suốt: vùng trong suốt của design sẽ thành màu trắng. Chọn PNG để giữ nguyên.")
                    .color(t.text_dim)
                    .size(11.0),
            );
        }
    });
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label("Chất lượng JPEG xuất (1-100):");
        let mut quality = fields.get("quality").and_then(Value::as_i64).unwrap_or(60) as i32;
        if ui.add(egui::Slider::new(&mut quality, 10..=100).suffix("%")).changed() {
            fields.insert("quality".into(), json!(quality));
        }
    });

    ui.add_space(8.0);
    ui.label(RichText::new("Cấu trúc lưu ảnh: {Export}/{Tên Design}/{Tên Template} {Tên Design}.jpeg").color(t.text_dim).size(11.0).italics());
    ui.add_space(4.0);
}

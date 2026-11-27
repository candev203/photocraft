//! The WL Tools script dialogs: Browse… fills the folder, OK runs the engine command.
use crate::PhotocraftApp;
use crate::file_dialog::{FileDialogAnswer, FileDialogRequest};
use egui::vec2;
use egui_kittest::{Harness, kittest::Queryable};
use photocraft_color::{Color, ColorMode, SampleType};
use photocraft_doc::{Document, Size};
use serde_json::{Value, json};

fn harness(answers: Vec<Option<FileDialogAnswer>>) -> (Harness<'static, PhotocraftApp>, std::rc::Rc<std::cell::RefCell<Vec<FileDialogRequest>>>) {
    let (show, asked) = crate::file_dialog::fake(answers);
    let h = Harness::builder().with_size(vec2(1440.0, 900.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services { file_dialog: Some(show), ..Default::default() })
    });
    (h, asked)
}

fn field(h: &Harness<'_, PhotocraftApp>, key: &str) -> Option<Value> {
    h.state().ui.dialogs.last().and_then(|d| d.fields.get(key).cloned())
}

fn png_at(dir: &std::path::Path, name: &str, dpi: f32) -> std::path::PathBuf {
    let mut doc = Document::with_background("img", Size::new(8, 6), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    doc.resolution_dpi = dpi;
    let path = dir.join(name);
    std::fs::write(&path, photocraft_io::export(&doc, "png", &Default::default()).unwrap().bytes).unwrap();
    path
}

#[test]
fn set_dpi_dialog_picks_the_folder_and_rewrites_its_images() {
    let dir = tempfile::tempdir().unwrap();
    let png = png_at(dir.path(), "a.png", 72.0);
    let folder = dir.path().to_string_lossy().into_owned();
    let (mut h, asked) = harness(vec![Some(FileDialogAnswer::FolderTo(folder.clone()))]);
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "wl.setDpi", json!({})).unwrap();
    h.run_steps(4);
    assert_eq!(field(&h, "resolution"), Some(json!(300)));
    assert!(!super::can_confirm(&h.state().ui.dialogs.last().unwrap().fields), "OK waits for a folder");
    h.get_by_label("Browse…").click();
    h.run_steps(4);
    assert!(matches!(asked.borrow().as_slice(), [FileDialogRequest::Folder { .. }]));
    assert_eq!(field(&h, "input"), Some(json!(folder)));
    h.get_by_label("OK").click();
    h.run_steps(4);
    assert!(h.state().ui.dialogs.is_empty(), "{}", h.state().ui.status);
    let doc = photocraft_io::import("a.png", &std::fs::read(&png).unwrap()).unwrap().document;
    assert_eq!(doc.resolution_dpi, 300.0);
}

#[test]
fn export_layers_dialog_needs_a_document_and_exports_each_layer() {
    let (mut h, _) = harness(vec![]);
    let ctx = h.ctx.clone();
    assert!(crate::menus::invoke(h.state_mut(), &ctx, "wl.exportLayersToFiles", json!({})).is_err(), "no document, no dialog");

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_string_lossy().into_owned();
    let (mut h, _) = harness(vec![Some(FileDialogAnswer::FolderTo(folder.clone()))]);
    h.state_mut().run("file.new", json!({"width": 32, "height": 16})).unwrap();
    h.state_mut().run("layer.new.layer", json!({"name": "Top"})).unwrap();
    h.state_mut().sync_views();
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "wl.exportLayersToFiles", json!({})).unwrap();
    h.run_steps(4);
    assert_eq!(field(&h, "fileType"), Some(json!("png24")));
    assert_eq!(field(&h, "naming"), Some(json!("layerName")));
    h.get_by_label("Browse…").click();
    h.run_steps(4);
    assert_eq!(field(&h, "destination"), Some(json!(folder)));
    h.get_by_label("OK").click();
    h.run_steps(4);
    assert!(h.state().ui.dialogs.is_empty(), "{}", h.state().ui.status);
    assert!(dir.path().join("Top.png").exists(), "{:?}", std::fs::read_dir(dir.path()).unwrap().collect::<Vec<_>>());
    assert!(dir.path().join("Background.png").exists());
    // The next time, the dialog opens with these settings.
    let remembered = h.state().session.prefs().dialogs.get("wl.exportLayersToFiles").cloned();
    assert_eq!(remembered.and_then(|v| v.get("destination").cloned()), Some(json!(folder)));
}

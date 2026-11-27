//! Picking another layer in the Layers panel while drawing with the Pen keeps the path being
//! drawn, as in Photoshop. Selecting a layer moves the document's revision on without an edit, and
//! the draft was dropped ("Pen draft cancelled because its source document or path changed").

use super::*;
use photocraft_doc::LayerId;

/// A document with two layers, the second one active; the first one's id.
fn app() -> (PhotocraftApp, LayerId) {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 200, "height": 200})).unwrap();
    let first = app.session.active().unwrap().active_layer.unwrap();
    app.run("layer.new.layer", json!({})).unwrap();
    app.sync_views();
    app.ui.tool = Tool::Pen;
    (app, first)
}

fn click(app: &mut PhotocraftApp, x: f64, y: f64) {
    pen_down(app, x, y, false);
    pen_up(app);
}

/// A Layers panel row click: the command the panel runs, then the frame's bookkeeping.
fn pick_layer(app: &mut PhotocraftApp, layer: LayerId) {
    app.run("layer.select", json!({"layer": layer.0})).unwrap();
    app.sync_views();
}

fn active_layer(app: &PhotocraftApp) -> Option<LayerId> {
    app.session.active().unwrap().active_layer
}

#[test]
fn a_path_being_drawn_survives_picking_another_layer_and_carries_on() {
    let (mut app, first) = app();
    app.ui.tool_options.vector_mode = "path".into();
    click(&mut app, 20.0, 20.0);
    click(&mut app, 120.0, 20.0);
    pick_layer(&mut app, first);
    let pen = app.ui.pen.as_ref().expect("the path being drawn is still there");
    assert_eq!(pen.knots.len(), 2);
    assert!(!app.ui.status_error, "{}", app.ui.status);
    // Drawing carries on, and Enter finishes all of it into the Work Path.
    click(&mut app, 120.0, 120.0);
    pen_enter(&mut app);
    assert!(app.ui.pen.is_none());
    let st = app.session.active().unwrap();
    assert_eq!(st.doc.work_path.as_ref().unwrap().subpaths[0].knots.len(), 3);
    assert_eq!(st.active_layer, Some(first), "the layer picked stays active");
}

#[test]
fn a_shape_being_drawn_survives_picking_another_layer() {
    let (mut app, first) = app();
    app.ui.tool_options.vector_mode = "shape".into();
    let layers = |app: &PhotocraftApp| app.session.active().unwrap().doc.walk().len();
    let before = layers(&app);
    click(&mut app, 20.0, 20.0);
    click(&mut app, 120.0, 20.0);
    pick_layer(&mut app, first);
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(2), "the shape being drawn is still there");
    click(&mut app, 120.0, 120.0);
    pen_enter(&mut app);
    assert!(app.ui.pen.is_none());
    assert_eq!(layers(&app), before + 1, "Enter made the shape layer");
    let st = app.session.active().unwrap();
    let shape = st.active_layer.and_then(|id| st.doc.layer(id)).unwrap();
    let LayerContent::Shape(sh) = &shape.content else { panic!("the new shape layer is active") };
    assert_eq!(sh.path.subpaths[0].knots.len(), 3);
    assert_ne!(active_layer(&app), Some(first));
}

/// Hiding or showing a layer while drawing keeps the path being drawn, as in Photoshop, and so do
/// other edits that leave the document's paths alone; drawing carries on. Each edit dropped it.
#[test]
fn a_path_being_drawn_survives_hiding_a_layer_and_other_edits_that_leave_the_paths_alone() {
    let (mut app, first) = app();
    app.ui.tool_options.vector_mode = "path".into();
    click(&mut app, 20.0, 20.0);
    click(&mut app, 120.0, 20.0);
    for (command, params) in [
        ("layer.setProps", json!({"layer": first.0, "visible": false})),
        ("layer.setProps", json!({"layer": first.0, "visible": true})),
        ("select.all", json!({})),
    ] {
        app.run(command, params.clone()).unwrap();
        app.sync_views();
        let pen = app.ui.pen.as_ref().unwrap_or_else(|| panic!("{command} {params}: the path being drawn is still there"));
        assert_eq!(pen.knots.len(), 2, "{command} {params}");
        assert!(!app.ui.status_error, "{command} {params}: {}", app.ui.status);
    }
    click(&mut app, 120.0, 120.0);
    pen_enter(&mut app);
    assert!(app.ui.pen.is_none());
    assert_eq!(app.session.active().unwrap().doc.work_path.as_ref().unwrap().subpaths[0].knots.len(), 3, "Enter finished all of it");
}

#[test]
fn an_edit_to_the_paths_or_the_canvas_under_the_path_being_drawn_still_drops_it() {
    // The draft's commit reads the document's paths and places its anchors on the canvas: an edit
    // to either still ends it.
    for (command, params) in [
        ("path.set", json!({"name": "Saved", "path": {"subpaths": [{"closed": false, "knots": [[10.0, 100.0], [90.0, 100.0]]}]}})),
        ("image.canvasSize", json!({"width": 260, "height": 220, "anchor": "center"})),
    ] {
        let (mut app, _) = app();
        app.ui.tool_options.vector_mode = "path".into();
        click(&mut app, 20.0, 20.0);
        click(&mut app, 120.0, 20.0);
        app.run(command, params.clone()).unwrap();
        app.sync_views();
        assert!(app.ui.pen.is_none(), "{command} {params}");
    }
}

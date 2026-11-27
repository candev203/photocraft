//! The bend handle of a preset warp: the one square that bends the whole picture.

use super::super::tests::app_with_square;
use super::super::warp::warp_pointer;
use super::*;
use crate::PhotocraftApp;
use photocraft_geom::warp::WarpStyle;
use serde_json::json;

const BOX: [f64; 4] = [56.0, 56.0, 456.0, 356.0];
const TOL: f64 = 4.0;
const NONE: egui::Modifiers = egui::Modifiers::NONE;

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn warp(app: &PhotocraftApp) -> Warp {
    app.ui.transform.as_ref().and_then(|t| t.warp.clone()).expect("Warp mode")
}

/// Edit › Transform › Warp on the active layer, then `style` at `bend` picked in the options bar.
fn warping(mut app: PhotocraftApp, style: WarpStyle, bend: f64) -> PhotocraftApp {
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut app, &ctx, "edit.transform.warp", json!({})).unwrap();
    let w = app.ui.transform.as_mut().and_then(|t| t.warp.as_mut()).expect("Warp mode");
    *w = Warp::preset(style, bend, w.bounds);
    app
}

fn drag(app: &mut PhotocraftApp, from: [f64; 2], to: [f64; 2]) {
    warp_pointer(app, ToolEvent::Down { x: from[0], y: from[1], pressure: 1.0 }, TOL, NONE);
    warp_pointer(app, ToolEvent::Move { x: to[0], y: to[1], pressure: 1.0 }, TOL, NONE);
    warp_pointer(app, ToolEvent::Up { x: to[0], y: to[1] }, TOL, NONE);
}

#[test]
fn every_preset_puts_its_handle_where_the_bend_moves_it() {
    for vertical in [false, true] {
        for style in WarpStyle::PRESETS {
            let at = |bend| bend_handle(&Warp { vertical, ..Warp::preset(style, bend, BOX) }).expect("a preset has the handle");
            let (a, b) = (at(20.0), at(60.0));
            assert!(dist(a, b) > 10.0, "{style:?} (vertical {vertical}): the handle stays at {a:?}");
        }
    }
    assert!(bend_handle(&Warp::custom(photocraft_geom::warp::BezierMesh::identity(BOX, 1, 1), BOX)).is_none());
}

#[test]
fn dragging_the_handle_bends_the_preset_and_keeps_it_a_preset() {
    let mut app = warping(app_with_square(512, photocraft_geom::Rect::new(56, 56, 456, 356)), WarpStyle::Arc, 33.33);
    let w0 = warp(&app);
    let h0 = bend_handle(&w0).unwrap();
    // A press that doesn't move changes nothing, not even to the tenth the Bend field shows.
    drag(&mut app, h0, h0);
    assert_eq!(warp(&app), w0);
    // Up: the arc bends further, its handle follows the pointer, and it stays an Arc.
    let up = [h0[0] + 2.0, h0[1] - 40.0];
    drag(&mut app, h0, up);
    let w = warp(&app);
    assert_eq!((w.style, w.mesh.is_none()), (WarpStyle::Arc, true), "still the preset");
    assert!(w.bend > w0.bend, "bent further: {}", w.bend);
    assert!(dist(bend_handle(&w).unwrap(), up) < 2.5, "the handle is under the pointer");
    assert!(app.transform_preview.as_ref().unwrap().warp_drag.is_none(), "let go");
    // Far down: the arc turns over, as far as the Bend field goes.
    let h = bend_handle(&w).unwrap();
    drag(&mut app, h, [h[0], h[1] + 5000.0]);
    let bend = warp(&app).bend;
    assert!((-100.0..0.0).contains(&bend), "turned over within the field's range: {bend}");
}

#[test]
fn type_takes_its_style_bend_from_the_handle() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 400, "height": 200})).unwrap();
    app.sync_views();
    app.run("type.create", json!({"x": 20, "y": 120, "text": "Hello world"})).unwrap();
    let mut app = warping(app, WarpStyle::Arc, 20.0);
    let h0 = bend_handle(&warp(&app)).unwrap();
    drag(&mut app, h0, [h0[0], h0[1] - 15.0]);
    let w = warp(&app);
    assert_eq!(w.style, WarpStyle::Arc);
    assert!(w.bend > 20.0, "bent further: {}", w.bend);
}

#[test]
fn the_handle_is_drawn_as_a_square_on_a_preset() {
    let app = warping(app_with_square(512, photocraft_geom::Rect::new(56, 56, 456, 356)), WarpStyle::Flag, 50.0);
    let mut h = egui_kittest::Harness::builder().with_size(vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        app
    });
    h.run_steps(4);
    let at = bend_handle(&warp(h.state())).unwrap();
    let xf = ViewXform::active(h.state()).unwrap();
    let p = xf.to_screen(at[0] as f32, at[1] as f32);
    let square =
        h.output().shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect.center().distance(p) < 0.5 && r.fill != Color32::TRANSPARENT));
    assert!(square, "a square at {p:?}");
}

//! The Layers panel's pixel thumbnail follows Eraser strokes.

use egui::vec2;
use egui_kittest::Harness;
use photocraft_doc::LayerId;
use photocraft_engine::brush_cmds::LiveStroke;
use photocraft_engine::paint::StrokePoint;
use serde_json::json;

use crate::PhotocraftApp;
use crate::mask_thumbs_ui::THUMB_LAYER;

fn harness() -> (Harness<'static, PhotocraftApp>, u64) {
    let mut s = photocraft_engine::Session::new();
    s.execute("file.new", json!({"width": 400, "height": 200})).unwrap();
    let id = s.execute("layer.new.layer", json!({"name": "Ink"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("edit.fill", json!({"contents": "black"})).unwrap();
    let mut h = Harness::builder().with_size(vec2(1440.0, 1000.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        PhotocraftApp::new(s, crate::Services::default())
    });
    let ctx = h.ctx.clone();
    let (req, _rx) = crate::control::ControlRequest::new("ui.set", json!({"dockTabs": {"layers": 0}}));
    crate::control::handle(h.state_mut(), &ctx, &req);
    h.run_steps(8);
    (h, id)
}

fn rev(h: &Harness<'static, PhotocraftApp>, id: u64) -> u64 {
    h.state().thumbs.get(&(LayerId(id), THUMB_LAYER)).map(|(r, _)| *r).expect("layer thumbnail drawn")
}

#[test]
fn an_eraser_stroke_refreshes_the_layer_thumbnail() {
    let (mut h, id) = harness();
    let before = rev(&h, id);
    let pts = json!([[20, 100, 1], [380, 100, 1]]);
    h.state_mut().run("paint.stroke", json!({"brush": {"size": 120}, "erase": true, "target": "pixels", "points": pts})).unwrap();
    h.run_steps(4);
    assert_ne!(before, rev(&h, id), "rebuilt after a rendered Eraser stroke");
}

#[test]
fn a_live_eraser_stroke_refreshes_the_layer_thumbnail() {
    let (mut h, id) = harness();
    let before = rev(&h, id);
    let pts = [[20.0, 100.0, 1.0], [200.0, 100.0, 1.0], [380.0, 100.0, 1.0]];
    let mut p = json!({"brush": {"size": 120}, "erase": true, "target": "pixels", "points": [pts[0]]});
    let mut live = LiveStroke::begin_with(&h.state().session, "paint.stroke", &p).unwrap();
    live.push(&pts[1..].iter().map(|q| StrokePoint::new(q[0], q[1], q[2] as f32)).collect::<Vec<_>>()).unwrap();
    p["points"] = json!(pts);
    p["seed"] = json!(live.seed);
    h.state_mut().session.offer_live_stroke(live).unwrap();
    let r = h.state_mut().run("paint.stroke", p).unwrap();
    assert_eq!(r["fromLive"], true);
    h.run_steps(4);
    assert_ne!(before, rev(&h, id), "rebuilt after a live Eraser stroke");
}

/// With Clip Thumbnails to Layer Bounds, erasing part of a layer shrinks its thumbnail's frame to
/// what is left: erased pixels are no content, whatever colour they had.
#[test]
fn erasing_shrinks_a_clipped_thumbnail_to_what_is_left() {
    let mut s = photocraft_engine::Session::new();
    s.execute("file.new", json!({"width": 400, "height": 200})).unwrap();
    let id = s.execute("layer.new.layer", json!({"name": "Ink"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("prefs.set", json!({"path": "interface.clipThumbnailsToLayerBounds", "value": true})).unwrap();
    // Erase the right half (a hard brush, several passes).
    for y in (0..=200).step_by(40) {
        let pts = json!([[230, y, 1], [420, y, 1]]);
        s.execute("paint.stroke", json!({"brush": {"size": 120, "hardness": 1.0}, "erase": true, "target": "pixels", "points": pts})).unwrap();
    }
    let surface = s.active().unwrap().doc.layer(LayerId(id)).unwrap().surface().unwrap().clone();
    let a = surface.rgba(390, 100);
    assert_eq!(a[3], 0.0, "erased: {a:?}");
    let frame = crate::app::layer_thumb_frame(s.active().unwrap().doc.layer(LayerId(id)).unwrap(), s.active().unwrap().doc.bounds(), true);
    assert!(frame.x1 <= 240, "the thumbnail frames what is left: {frame:?}");
}

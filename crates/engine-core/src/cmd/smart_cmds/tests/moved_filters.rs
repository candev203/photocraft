//! Free Transform on a smart object whose smart filters work in document coordinates.
use super::*;

/// The alpha-weighted centre of the smart object's render.
fn centre(s: &Session) -> (f64, f64) {
    let c = active_smart(s).cache.unwrap();
    let b = c.content_bounds();
    let (mut sx, mut sy, mut sa) = (0.0, 0.0, 0.0);
    for y in b.y0..b.y1 {
        for x in b.x0..b.x1 {
            let a = f64::from(c.sample_channel(x, y, 3));
            (sx, sy, sa) = (sx + a * f64::from(x), sy + a * f64::from(y), sa + a);
        }
    }
    (sx / sa, sy / sa)
}

/// A Perspective Warp smart filter's planes move with the content: moving the layer by a
/// fraction of a pixel (a re-render) moves its warped render by the same amount. Left behind,
/// the planes warped the moved content through the old quads (a mockup layer moved with Free
/// Transform came out offset and smeared into streaks).
#[test]
fn perspective_warp_planes_follow_free_transform() {
    let mut s = session(8);
    paint(&mut s);
    let id = convert(&mut s);
    // The layout square around the content; the warp grows it 1.5× about its top-left.
    let src = [[0.0, 5.0], [40.0, 5.0], [40.0, 38.0], [0.0, 38.0]];
    let dst = src.map(|[x, y]| [x * 1.5, 5.0 + (y - 5.0) * 1.5]);
    s.execute("layer.smartObjects.perspectiveWarp", json!({"layer": id, "planes": [{"src": src, "dst": dst}]})).unwrap();
    let before = centre(&s);

    s.execute("edit.transform", json!({"layer": id, "matrix": [1, 0, 0, 1, 2.5, 0]})).unwrap();
    let after = centre(&s);
    assert!((after.0 - before.0 - 2.5).abs() < 0.3 && (after.1 - before.1).abs() < 0.3, "{before:?} -> {after:?}");
    let planes = &active_smart(&s).smart_filters[0].params["planes"][0];
    assert_eq!(planes["src"][1], json!([42.5, 5.0]));
    assert_eq!(planes["dst"][1], json!([62.5, 5.0]));
}

/// A whole-pixel Free Transform moves a smart object as the Move tool does: its render (here
/// standing in for Photoshop's, which our re-render need not match) shifts as it is.
#[test]
fn a_whole_pixel_free_transform_shifts_the_render() {
    let mut s = session(8);
    paint(&mut s);
    let id = convert(&mut s);
    let placed = active_smart(&s).transform;
    let red = [1.0, 0.0, 0.0, 1.0];
    s.edit("imported render", |doc, _| {
        let sm = smart_mut(doc, LayerId(id))?;
        let fmt = sm.cache.as_ref().map(Surface::format).unwrap_or(PixelFormat::RGBA8);
        let mut c = Surface::new(fmt);
        c.fill_rect(Rect::new(3, 4, 9, 7), &photocraft_raster::from_rgba(&fmt, red));
        sm.cache = Some(c);
        Ok(())
    })
    .unwrap();

    s.execute("edit.transform", json!({"layer": id, "rect": [3, 4, 9, 7], "quad": [[6, 2], [12, 2], [12, 5], [6, 5]]})).unwrap();
    let sm = active_smart(&s);
    let c = sm.cache.unwrap();
    assert_eq!(c.content_bounds(), Rect::new(6, 2, 12, 5), "shifted, not re-rendered");
    assert_eq!(sm.transform, Affine::translate(3.0, -2.0).mul(&placed));
    s.undo();
    assert_eq!(active_smart(&s).cache.unwrap().content_bounds(), Rect::new(3, 4, 9, 7));
}

use super::*;
use photocraft_doc::{Layer, LayerMask, VectorMask};

/// A document with a Background, a masked layer ("Masked": reveal-all mask with density 0.5,
/// unlinked, and a vector mask) and a plain one ("Plain"); returns their ids.
fn fixture() -> (Session, LayerId, LayerId, LayerId) {
    let mut s = crate::session();
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let ids = s
        .edit("Fixture", |doc, _| {
            let bg = doc.layers.first().map(|l| l.id).unwrap();
            let mut masked = Layer::raster("Masked", doc.pixel_format());
            masked.mask = Some(LayerMask { density: 0.5, linked: false, ..LayerMask::hide_all() });
            masked.vector_mask = Some(VectorMask::new(photocraft_doc::Path::default()));
            let plain = Layer::raster("Plain", doc.pixel_format());
            let ids = (bg, masked.id, plain.id);
            doc.layers.push(masked);
            doc.layers.push(plain);
            Ok(ids)
        })
        .unwrap();
    (s, ids.0, ids.1, ids.2)
}

fn layer(s: &Session, id: LayerId) -> Layer {
    s.active().unwrap().doc.layer(id).unwrap().clone()
}

#[test]
fn a_dragged_layer_mask_moves_to_the_target_and_undoes_in_one_step() {
    let (mut s, _, masked, plain) = fixture();
    let mask = layer(&s, masked).mask;
    s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0})).unwrap();
    assert_eq!(layer(&s, plain).mask, mask, "density, link and pixels travel with it");
    assert!(layer(&s, masked).mask.is_none(), "moved, not copied");
    assert!(layer(&s, masked).vector_mask.is_some(), "the other kind stays");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer(&s, masked).mask, mask);
    assert!(layer(&s, plain).mask.is_none());
}

#[test]
fn alt_drag_copies_and_vector_masks_move_too() {
    let (mut s, _, masked, plain) = fixture();
    s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0, "copy": true})).unwrap();
    assert_eq!(layer(&s, plain).mask, layer(&s, masked).mask);
    s.execute(VECTOR_MASK, json!({"from": masked.0, "to": plain.0})).unwrap();
    assert!(layer(&s, plain).vector_mask.is_some() && layer(&s, masked).vector_mask.is_none());
}

#[test]
fn an_existing_mask_is_replaced_only_when_asked() {
    let (mut s, _, masked, plain) = fixture();
    s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0, "copy": true})).unwrap();
    s.edit("Change", |doc, _| {
        doc.layer_mut(masked).unwrap().mask.as_mut().unwrap().density = 0.25;
        Ok(())
    })
    .unwrap();
    let err = s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0})).unwrap_err();
    assert!(err.to_string().contains("already has a layer mask"), "{err}");
    assert_eq!(layer(&s, plain).mask.unwrap().density, 0.5, "left alone");
    s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0, "replace": true})).unwrap();
    assert_eq!(layer(&s, plain).mask.unwrap().density, 0.25);
}

#[test]
fn the_background_becomes_a_layer_to_take_the_mask() {
    let (mut s, bg, masked, _) = fixture();
    s.execute(LAYER_MASK, json!({"from": masked.0, "to": bg.0})).unwrap();
    let st = s.active().unwrap();
    assert!(st.doc.layer(bg).unwrap().mask.is_some());
    assert!(!st.doc.is_background(bg), "no longer the Background");
}

#[test]
fn locked_layers_and_shape_targets_refuse_and_change_nothing() {
    let (mut s, _, masked, plain) = fixture();
    s.edit("Lock", |doc, _| {
        doc.layer_mut(plain).unwrap().locks.all = true;
        Ok(())
    })
    .unwrap();
    assert!(s.execute(LAYER_MASK, json!({"from": masked.0, "to": plain.0})).is_err());
    assert!(layer(&s, masked).mask.is_some() && layer(&s, plain).mask.is_none());
    s.execute("shape.create", json!({"kind": "rect", "rect": [1, 1, 5, 5], "fill": "#000000"})).unwrap();
    let shape = s.active().unwrap().active_layer.unwrap();
    assert!(matches!(layer(&s, shape).content, LayerContent::Shape(_)));
    let err = s.execute(VECTOR_MASK, json!({"from": masked.0, "to": shape.0})).unwrap_err();
    assert!(err.to_string().contains("shape layer"), "{err}");
    assert!(layer(&s, masked).vector_mask.is_some());
}

/// Rule 9: bad params are errors, never panics.
#[test]
fn bad_params_fail_gracefully() {
    let (mut s, _, masked, plain) = fixture();
    for p in [
        json!(null),
        json!([]),
        json!({}),
        json!({"from": masked.0}),
        json!({"from": masked.0, "to": masked.0}),
        json!({"from": plain.0, "to": masked.0, "replace": true}),
        json!({"from": masked.0, "to": 999_999}),
        json!({"from": -1, "to": plain.0}),
        json!({"from": masked.0, "to": plain.0, "copy": "yes"}),
        json!({"from": "nope", "to": plain.0}),
    ] {
        for id in [LAYER_MASK, VECTOR_MASK] {
            assert!(s.execute(id, p.clone()).is_err(), "{id} {p}");
        }
    }
    assert!(layer(&s, masked).mask.is_some() && layer(&s, plain).mask.is_none());
}

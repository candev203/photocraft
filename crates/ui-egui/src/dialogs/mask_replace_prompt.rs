//! A mask thumbnail dragged onto another layer moves the mask there, ⌥-drag copies it
//! (`layer.layerMask.moveTo`, `layer.vectorMask.moveTo`). When that layer already has that kind of
//! mask, Photoshop asks first: "Replace layer mask?" OK replaces it, Cancel leaves both alone.
//!
//! The prompt is an ordinary dialog in the UI state: `ui.inspect` shows it, `ui.dialog.confirm`
//! replaces and `ui.dialog.cancel` keeps the target's mask. Agents can skip it with
//! `"replace": true`.

use photocraft_doc::LayerId;
use photocraft_engine::mask_move_cmds::{LAYER_MASK, VECTOR_MASK};
use serde_json::{Map, Value, json};

use crate::PhotocraftApp;
use crate::mask_thumbs_ui::MaskKind;
use crate::state::DialogKind;

const MARK: &str = "__maskReplace";

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.contains_key(MARK)
}

/// The action a mask thumbnail dropped on layer `to` pushes (`copy` with ⌥ held).
pub fn drop_action(from: u64, to: u64, kind: MaskKind, copy: bool) -> (String, Value) {
    let command = if kind == MaskKind::Vector { VECTOR_MASK } else { LAYER_MASK };
    // `layer.layerMask.moveTo` takes `from` as an alias of its `layer`.
    (command.into(), json!({"from": from, "to": to, "copy": copy}))
}

fn has(l: &photocraft_doc::Layer, vector: bool) -> bool {
    if vector { l.vector_mask.is_some() } else { l.mask.is_some() }
}

/// Opens the prompt when the move would replace the target's mask; `None` lets the command run.
pub fn intercept(app: &mut PhotocraftApp, command: &str, params: &Value) -> Option<Result<Value, String>> {
    let vector = match command {
        LAYER_MASK => false,
        VECTOR_MASK => true,
        _ => return None,
    };
    if params.get("replace").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let (from, to) = (params.get("from").and_then(Value::as_u64)?, params.get("to").and_then(Value::as_u64)?);
    let state = app.session.active()?;
    // Only a real replacement asks; anything else is the command's to accept or refuse.
    state.doc.layer(LayerId(from)).filter(|l| has(l, vector))?;
    state.doc.layer(LayerId(to)).filter(|l| from != to && has(l, vector))?;
    let message = if vector { "Replace vector mask?" } else { "Replace layer mask?" };
    let copy = params.get("copy").and_then(Value::as_bool).unwrap_or(false);
    let fields = json!({MARK: true, "kind": if vector { "vector" } else { "pixel" }, "__label": if vector { "Replace Vector Mask" } else { "Replace Layer Mask" },
        "message": message, "document": state.doc.id.0, "from": from, "to": to, "copy": copy});
    if app.ui.dialogs.iter().any(|d| owns(&d.fields)) {
        return Some(Ok(json!({"confirmationPending": true})));
    }
    let id = app.ui.open_dialog(DialogKind::Command, fields.as_object().cloned().unwrap_or_default());
    Some(Ok(json!({"dialog": id, "confirmationPending": true})))
}

pub fn body(ui: &mut egui::Ui, fields: &Map<String, Value>) {
    ui.label(tl!(fields.get("message").and_then(Value::as_str).unwrap_or("Replace layer mask?")));
}

/// OK: move (or copy) the mask over the target's, if both layers still have theirs.
pub fn confirm(app: &mut PhotocraftApp, fields: &Map<String, Value>) -> Result<Value, String> {
    let state = app.session.active().ok_or(tl!("The document is closed"))?;
    let vector = fields.get("kind").and_then(Value::as_str) == Some("vector");
    let same = fields.get("document").and_then(Value::as_u64) == Some(state.doc.id.0);
    let layer = |key: &str| fields.get(key).and_then(Value::as_u64).filter(|id| same && state.doc.layer(LayerId(*id)).is_some_and(|l| has(l, vector)));
    let (Some(from), Some(to)) = (layer("from"), layer("to")) else {
        return Err(tl!("The layers or their masks changed. Drag the mask again.").into());
    };
    let copy = fields.get("copy").and_then(Value::as_bool).unwrap_or(false);
    let command = if vector { VECTOR_MASK } else { LAYER_MASK };
    app.run_command(command, json!({"from": from, "to": to, "copy": copy, "replace": true}))
}

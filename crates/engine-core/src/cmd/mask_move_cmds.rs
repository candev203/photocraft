//! Drag a vector mask from one layer onto another in the Layers panel: the mask moves there, or
//! with ⌥ held a copy lands there and the original stays (Photoshop). A layer that already has a
//! vector mask keeps it unless the caller confirmed the replacement (`replace`), as Photoshop asks
//! "Replace the vector mask?". One history step either way. Layer masks move with
//! `layer.layerMask.moveTo` (`ops::move_mask`), which also takes `from` for the mask's layer.
//!
//! The mask keeps its document position, density, feather, link and enabled state: masks live
//! in document coordinates, so the same pixels hide the same place on the target layer.

use photocraft_doc::{LayerContent, LayerId};
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

pub const LAYER_MASK: &str = "layer.layerMask.moveTo";
pub const VECTOR_MASK: &str = "layer.vectorMask.moveTo";

const PARAMS: &str =
    r##"{"from":id,"to":id,"copy":bool=false,"replace":bool=false} (copy: the source keeps its mask; replace: overwrite a mask the target already has)"##;

const KIND: &str = "vector mask";

fn enabled(s: &Session) -> std::result::Result<(), String> {
    let st = s.active().ok_or("no document open")?;
    if st.doc.walk().len() < 2 { Err("needs two layers".into()) } else { Ok(()) }
}

/// A layer param (`from` or `to`): an id or a name, as `layer` takes.
fn layer(s: &Session, p: &Value, key: &str) -> Result<LayerId> {
    let v = p.get(key).ok_or_else(|| EngineError::BadParams { cmd: VECTOR_MASK.into(), msg: format!("`{key}` is required") })?;
    super::layer_params::explicit_layer(s, &json!({ "layer": v }))?
        .ok_or_else(|| EngineError::BadParams { cmd: VECTOR_MASK.into(), msg: format!("`{key}` must be a layer") })
}

fn flag(p: &Value, key: &str) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| EngineError::BadParams { cmd: VECTOR_MASK.into(), msg: format!("`{key}` must be true or false") }),
    }
}

fn move_mask(s: &mut Session, p: &Value) -> Result<Value> {
    if !p.is_object() {
        return Err(EngineError::BadParams { cmd: VECTOR_MASK.into(), msg: "expected an object".into() });
    }
    let (from, to) = (layer(s, p, "from")?, layer(s, p, "to")?);
    let (copy, replace) = (flag(p, "copy")?, flag(p, "replace")?);
    if from == to {
        return Err(EngineError::Other(format!("the {KIND} is already on that layer")));
    }
    let label = if copy { "Copy Vector Mask" } else { "Move Vector Mask" };
    s.edit(label, |doc, _| {
        if doc.layer(from).is_none() {
            return Err(EngineError::NoLayer(from));
        }
        let target = doc.layer(to).ok_or(EngineError::NoLayer(to))?;
        if doc.layer(from).is_none_or(|l| l.vector_mask.is_none()) {
            return Err(EngineError::Other(format!("the layer has no {KIND}")));
        }
        if matches!(target.content, LayerContent::Shape(_)) {
            return Err(EngineError::Other("a shape layer's path is already its vector mask".into()));
        }
        if target.vector_mask.is_some() && !replace {
            return Err(EngineError::Other(format!("layer \"{}\" already has a {KIND}", target.name)));
        }
        super::enabled::check_all_unlocked(doc, to)?;
        if !copy {
            super::enabled::check_all_unlocked(doc, from)?;
        }
        let source = doc.layer_mut(from).ok_or(EngineError::NoLayer(from))?;
        let vector = if copy { source.vector_mask.clone() } else { source.vector_mask.take() };
        // The Background can't hold a mask: it becomes "Layer 0" first, as adding one does.
        crate::extra_cmds::background_to_layer_for_mask(doc, to);
        doc.layer_mut(to).ok_or(EngineError::NoLayer(to))?.vector_mask = vector;
        Ok(())
    })?;
    Ok(Value::Null)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec { id: VECTOR_MASK, label: "Move Vector Mask", menu: &[], shortcut: None, params: PARAMS, enabled, run: move_mask, journal: true }]
}

#[cfg(test)]
mod tests;

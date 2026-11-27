//! WL Tools › Set DPI to 300…: give every JPEG, PNG and TIFF in a folder a new resolution without
//! resampling, and save each file over itself in its own format.
//!
//! It replaces the Photoshop script `Set_DPI_to_300.jsx` (Image Size with Resample off, then
//! Save As over the same file: JPEG at quality 12, PNG, TIFF). Only the resolution changes; the
//! pixels are left as they are. A file that already has the resolution is not rewritten, so a JPEG
//! is not recompressed for nothing. Every write is crash-safe (temp file and rename), so a failed
//! save leaves the original file whole.

use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::file_cmds::{SaveOpts, encode, extension, file_name, import, list_images, read_file, tiff_would_write_layers, write_file};
use crate::{EngineError, Result, Session};

const CMD: &str = "wl.setDpi";

/// The extensions the script takes (`/\.(jpg|jpeg|png|tif|tiff)$/i`).
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff"];

/// The highest resolution accepted, in pixels per inch (Photoshop's Image Size limit).
const MAX_DPI: f64 = 30_000.0;

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: CMD.into(), msg: msg.into() }
}

/// The resolution asked for: `resolution`, 300 when absent.
fn resolution_param(p: &Value) -> Result<f32> {
    match p.get("resolution") {
        None | Some(Value::Null) => Ok(300.0),
        Some(v) => {
            let r = v
                .as_f64()
                .filter(|r| r.is_finite() && *r >= 1.0 && *r <= MAX_DPI)
                .ok_or_else(|| bad(format!("`resolution` must be a number from 1 to {MAX_DPI}, got {v}")))?;
            Ok(r as f32)
        }
    }
}

/// Whether `path` is one of the files the script rewrites.
fn takes(path: &str) -> bool {
    extension(path).is_some_and(|ext| EXTENSIONS.contains(&ext.as_str()))
}

/// How a file is written back: JPEG at the best quality (the script's quality 12), a layered TIFF
/// with its layers so nothing is lost, everything else with the format's defaults.
fn save_opts(doc: &photocraft_doc::Document, ext: &str) -> SaveOpts {
    match ext {
        "jpg" | "jpeg" => SaveOpts { quality: Some(12.0), ..SaveOpts::default() },
        "tif" | "tiff" => SaveOpts { tiff_layers: tiff_would_write_layers(doc), ..SaveOpts::default() },
        _ => SaveOpts::default(),
    }
}

/// Sets one file's resolution. `Ok(false)`: it already had it and was left untouched.
fn set_file_dpi(path: &str, dpi: f32) -> Result<bool> {
    let ext = extension(path).unwrap_or_default();
    let mut doc = import(&file_name(path), &read_file(path)?)?;
    if (doc.resolution_dpi - dpi).abs() < 0.005 {
        return Ok(false);
    }
    doc.resolution_dpi = dpi;
    let (bytes, _warnings) = encode(&doc, path, save_opts(&doc, &ext))?;
    write_file(path, &bytes)?;
    Ok(true)
}

/// WL Tools › Set DPI to 300…: the files of folder `input` get `resolution` ppi, pixels unchanged.
pub fn set_dpi(_: &mut Session, p: &Value) -> Result<Value> {
    let dir = p
        .get("input")
        .or_else(|| p.get("folder"))
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty())
        .ok_or_else(|| bad("missing `input` (the folder of images)"))?;
    let dpi = resolution_param(p)?;
    let paths: Vec<String> = list_images(dir)?.into_iter().filter(|path| takes(path)).collect();
    if paths.is_empty() {
        return Err(EngineError::Other(format!("no JPEG, PNG or TIFF files in {dir}")));
    }
    let (mut files, mut unchanged, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        match set_file_dpi(&path, dpi) {
            Ok(true) => files.push(path),
            Ok(false) => unchanged.push(path),
            Err(e) => errors.push(json!({"file": path, "error": e.to_string()})),
        }
    }
    Ok(json!({"resolution": dpi, "files": files, "unchanged": unchanged, "errors": errors}))
}

const PARAMS: &str = r#"{"input":folder (its JPEG, PNG and TIFF files, not subfolders),"resolution":1..30000=300 (pixels per inch; the pixels are not resampled)} → {"resolution", "files":[rewritten], "unchanged":[already at the resolution], "errors":[{"file","error"}]} (each file is saved over itself in its own format: JPEG at quality 12, a layered TIFF keeps its layers)"#;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "wl.setDpi",
            label: "Set DPI to 300…",
            menu: &["WL Tools"],
            shortcut: None,
            params: PARAMS,
            enabled: crate::file_cmds::native,
            run: set_dpi,
            journal: false,
        },
        // The name of the Photoshop script it replaces, for scripts and agents.
        CommandSpec {
            id: "file.scripts.setDpiTo300",
            label: "Set DPI to 300…",
            menu: &[],
            shortcut: None,
            params: PARAMS,
            enabled: crate::file_cmds::native,
            run: set_dpi,
            journal: false,
        },
    ]
}

#[cfg(test)]
mod tests;

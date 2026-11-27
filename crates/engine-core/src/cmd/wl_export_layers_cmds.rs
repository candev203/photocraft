//! WL Tools › Export Layers To Files (Fast)…: one file per layer, with the options of the
//! Photoshop script "Export Layers To Files (Fast)" v2.6 (its behaviour, not its code).
//!
//! Every layer (inside groups too) is exported on its own: the other exported layers are hidden,
//! the groups around it are shown, and adjustment layers keep their visibility, so they still apply.
//! Options:
//!
//! * **Export**: all layers or those in the selected layers/groups; visible layers only; layers
//!   whose name starts with a prefix (`!`) skipped.
//! * **Filenames**: layer name (with or without its extension), parent groups and layer name, or
//!   an index (descending or ascending); a prefix and suffix with tokens (`{i}`…`{iiii}` index,
//!   `{ln}` layer name, `{dn}` document name, `{YYYY}` `{YY}` `{MM}` `{M}` `{DD}` `{D}` `{HH}` `{mm}`
//!   `{ss}` `{sss}` UTC date and time); a delimiter for spaces; letter case; existing files get a
//!   `-001` suffix unless overwritten.
//! * **Output**: groups as folders, top groups as folders, top groups merged as layers, the top
//!   layer as a foreground or the bottom layer as a background in every file.
//! * **Modify**: trim to each layer, trim transparent pixels, or one combined trim; padding; scale.
//! * **Export As**: PNG-24, PNG-8 (Save for Web), JPG, TIFF, PDF, TGA, BMP or flat PSD, each with
//!   the options PhotoCraft's writers have.

use std::collections::HashSet;

use photocraft_color::Color;
use photocraft_doc::{Document, Fill, Layer, LayerContent, LayerId};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::file_cmds::{SaveOpts, encode, flattened_checked, join, write_file};
use crate::{EngineError, Result, Session};

const CMD: &str = "wl.exportLayersToFiles";

/// The most numbered names tried for one file before giving up (the script's limit).
const MAX_UNIQUE: u32 = 100;
/// The largest side an export may grow to through Scale or Padding.
const MAX_SIDE: f64 = 30_000.0;

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: CMD.into(), msg: msg.into() }
}

// ---------- options ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    All,
    Selected,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Naming {
    /// "Use layer name (strip extension)": everything from the first dot on is dropped.
    LayerName,
    /// "Use layer name (keep extension)".
    LayerNameKeepExtension,
    /// "Use layer and parent group names", outermost group first, separated by spaces.
    GroupAndLayerName,
    /// "Use index descending": the top layer is 1.
    IndexDescending,
    /// "Use index ascending": the bottom layer is 1.
    IndexAscending,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LetterCase {
    Keep,
    Lower,
    Upper,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trim {
    None,
    /// "Each Layer": crop to the layer's own pixels; an empty layer is skipped.
    Layer,
    /// "Each Layer (use trim())": trim the transparent pixels of what is exported.
    Transparent,
    /// "Combined": one trim to all exported layers together.
    Combined,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Matte {
    White,
    Black,
    Gray,
    Background,
    Foreground,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FileType {
    Png24 {
        transparency: bool,
        matte: Matte,
        interlaced: bool,
    },
    Png8 {
        palette: &'static str,
        colors: u32,
        dither: &'static str,
        dither_amount: u32,
        transparency: bool,
        matte: Matte,
        interlaced: bool,
    },
    /// Quality 0–100, as in the script (Photoshop's 0–12 scale × 100/12).
    Jpg {
        quality: u32,
        matte: Matte,
        format: photocraft_codecs::JpegFormat,
    },
    Tif {
        compression: photocraft_codecs::TiffCompression,
        transparency: bool,
    },
    Pdf,
    Tga {
        bits: photocraft_io::TgaBits,
    },
    Bmp,
    Psd,
}

impl FileType {
    fn extension(&self) -> &'static str {
        match self {
            FileType::Png24 { .. } | FileType::Png8 { .. } => "png",
            FileType::Jpg { .. } => "jpg",
            FileType::Tif { .. } => "tif",
            FileType::Pdf => "pdf",
            FileType::Tga { .. } => "tga",
            FileType::Bmp => "bmp",
            FileType::Psd => "psd",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub destination: String,
    pub target: Target,
    pub visible_only: bool,
    pub ignore_prefix: Option<String>,
    pub naming: Naming,
    pub delimiter: Option<String>,
    pub letter_case: LetterCase,
    pub prefix: String,
    pub suffix: String,
    pub overwrite: bool,
    pub groups_as_folders: bool,
    pub top_groups_as_folders: bool,
    pub top_groups_as_layers: bool,
    pub foreground: bool,
    pub background: bool,
    pub trim: Trim,
    pub padding: u32,
    pub scale: f64,
    pub file_type: FileType,
}

fn bool_param(p: &Value, key: &str, default: bool) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) => Err(bad(format!("`{key}` must be true or false, got {v}"))),
    }
}

fn string_param(p: &Value, key: &str) -> Result<Option<String>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(v) => Err(bad(format!("`{key}` must be a string, got {v}"))),
    }
}

/// The choice `key` names among `choices` (`(name, value)`), `default` when absent.
fn choice_param<T: Copy>(p: &Value, key: &str, choices: &[(&str, T)], default: T) -> Result<T> {
    let Some(name) = string_param(p, key)? else { return Ok(default) };
    choices.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, v)| *v).ok_or_else(|| {
        let names: Vec<&str> = choices.iter().map(|(n, _)| *n).collect();
        bad(format!("`{key}` is \"{name}\"; it is one of {}", names.join("|")))
    })
}

fn number_param(p: &Value, key: &str, min: f64, max: f64, default: f64) -> Result<f64> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            v.as_f64().filter(|n| n.is_finite() && (min..=max).contains(n)).ok_or_else(|| bad(format!("`{key}` must be a number from {min} to {max}, got {v}")))
        }
    }
}

const MATTES: &[(&str, Matte)] =
    &[("white", Matte::White), ("black", Matte::Black), ("gray", Matte::Gray), ("background", Matte::Background), ("foreground", Matte::Foreground)];

impl Options {
    pub fn from_params(p: &Value) -> Result<Self> {
        let destination = string_param(p, "destination")?
            .or(string_param(p, "dir")?)
            .filter(|d| !d.trim().is_empty())
            .ok_or_else(|| bad("missing `destination` (the output folder)"))?;
        let target = choice_param(p, "target", &[("all", Target::All), ("selected", Target::Selected)], Target::All)?;
        let ignore_prefix =
            if bool_param(p, "ignoreLayers", false)? { string_param(p, "ignorePrefix")?.or(Some("!".into())).filter(|s| !s.is_empty()) } else { None };
        let naming = choice_param(
            p,
            "naming",
            &[
                ("layerName", Naming::LayerName),
                ("layerNameKeepExtension", Naming::LayerNameKeepExtension),
                ("groupAndLayerName", Naming::GroupAndLayerName),
                ("indexDescending", Naming::IndexDescending),
                ("indexAscending", Naming::IndexAscending),
            ],
            Naming::LayerName,
        )?;
        // The script drops the characters a delimiter can't hold.
        let delimiter = if bool_param(p, "useDelimiter", false)? {
            let d = string_param(p, "delimiter")?.unwrap_or_else(|| "_".into());
            Some(
                d.chars()
                    .filter(|c| !matches!(c, '\\' | '/' | '*' | '?' | '|' | '.' | ':' | '"' | '<' | '>' | '%' | ',' | ';' | '=') && !c.is_control())
                    .collect::<String>(),
            )
            .filter(|d| !d.is_empty())
        } else {
            None
        };
        let letter_case =
            choice_param(p, "letterCase", &[("keep", LetterCase::Keep), ("lower", LetterCase::Lower), ("upper", LetterCase::Upper)], LetterCase::Keep)?;
        let trim = choice_param(
            p,
            "trim",
            &[("none", Trim::None), ("layer", Trim::Layer), ("transparent", Trim::Transparent), ("combined", Trim::Combined)],
            Trim::None,
        )?;
        let file_type = file_type_param(p)?;
        let mut o = Options {
            destination,
            target,
            visible_only: bool_param(p, "visibleOnly", false)?,
            ignore_prefix,
            naming,
            delimiter,
            letter_case,
            prefix: string_param(p, "prefix")?.unwrap_or_default(),
            suffix: string_param(p, "suffix")?.unwrap_or_default(),
            overwrite: bool_param(p, "overwrite", false)?,
            groups_as_folders: bool_param(p, "groupsAsFolders", false)?,
            top_groups_as_folders: bool_param(p, "topGroupsAsFolders", false)?,
            top_groups_as_layers: bool_param(p, "topGroupsAsLayers", false)?,
            foreground: bool_param(p, "foreground", false)?,
            background: bool_param(p, "background", false)?,
            trim,
            padding: number_param(p, "padding", 0.0, 10_000.0, 0.0)?.round() as u32,
            scale: number_param(p, "scale", 1.0, 1000.0, 100.0)?,
            file_type,
        };
        // Selected layers are exported over the rest of the document as it is, so a foreground
        // or background layer would be redundant (the script turns both off).
        if o.target == Target::Selected {
            o.foreground = false;
            o.background = false;
        }
        Ok(o)
    }
}

fn file_type_param(p: &Value) -> Result<FileType> {
    let kind = string_param(p, "fileType")?.unwrap_or_else(|| "png24".into()).to_ascii_lowercase().replace('-', "");
    let matte = |key: &str| choice_param(p, key, MATTES, Matte::White);
    Ok(match kind.as_str() {
        "png24" | "png" => FileType::Png24 {
            transparency: bool_param(p, "png24Transparency", true)?,
            matte: matte("png24Matte")?,
            interlaced: bool_param(p, "png24Interlaced", false)?,
        },
        "png8" => FileType::Png8 {
            palette: choice_param(
                p,
                "png8ColorReduction",
                &[
                    ("perceptual", "perceptual"),
                    ("selective", "selective"),
                    ("adaptive", "adaptive"),
                    ("restrictive", "restrictive"),
                    ("systemMac", "systemMac"),
                    ("systemWindows", "systemWindows"),
                ],
                "perceptual",
            )?,
            colors: number_param(p, "png8Colors", 2.0, 256.0, 256.0)?.round() as u32,
            dither: choice_param(p, "png8Dither", &[("none", "none"), ("diffusion", "diffusion"), ("pattern", "pattern"), ("noise", "noise")], "none")?,
            dither_amount: number_param(p, "png8DitherAmount", 0.0, 100.0, 100.0)?.round() as u32,
            transparency: bool_param(p, "png8Transparency", true)?,
            matte: matte("png8Matte")?,
            interlaced: bool_param(p, "png8Interlaced", false)?,
        },
        "jpg" | "jpeg" => FileType::Jpg {
            quality: number_param(p, "jpgQuality", 0.0, 100.0, 100.0)?.round() as u32,
            matte: matte("jpgMatte")?,
            format: choice_param(
                p,
                "jpgFormat",
                &[
                    ("baseline", photocraft_codecs::JpegFormat::Baseline),
                    ("optimized", photocraft_codecs::JpegFormat::Optimized),
                    ("progressive", photocraft_codecs::JpegFormat::Progressive),
                ],
                photocraft_codecs::JpegFormat::Baseline,
            )?,
        },
        "tif" | "tiff" => FileType::Tif {
            compression: choice_param(
                p,
                "tifCompression",
                &[
                    ("none", photocraft_codecs::TiffCompression::None),
                    ("lzw", photocraft_codecs::TiffCompression::Lzw),
                    ("zip", photocraft_codecs::TiffCompression::Deflate),
                ],
                photocraft_codecs::TiffCompression::Lzw,
            )?,
            transparency: bool_param(p, "tifTransparency", true)?,
        },
        "pdf" => FileType::Pdf,
        "tga" => FileType::Tga { bits: crate::file_cmds::tga_bits_param(p, CMD)?.unwrap_or(photocraft_io::TgaBits::Bits32) },
        "bmp" => FileType::Bmp,
        "psd" => FileType::Psd,
        other => return Err(bad(format!("`fileType` is \"{other}\"; it is one of png24|png8|jpg|tif|pdf|tga|bmp|psd"))),
    })
}

// ---------- layers ----------

/// One layer to export, with the groups around it (outermost first).
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: LayerId,
    pub name: String,
    pub groups: Vec<(LayerId, String)>,
    /// Visible itself and inside visible groups.
    pub visible: bool,
    /// Selected itself, or inside a selected group.
    pub selected: bool,
}

/// Deepest group nesting walked: a malformed document can't recurse without end.
const MAX_DEPTH: usize = 256;

/// The layers to export, top to bottom: every layer that isn't a group or an adjustment, inside
/// groups too. With `top_groups_as_layers` each non-empty top-level group is one layer ("Merge
/// Groups as Layers"). Adjustment layers are never exported; they keep applying to the others.
pub fn collect(doc: &Document, top_groups_as_layers: bool, selected: &HashSet<LayerId>) -> Vec<Entry> {
    struct Walk<'a> {
        selected: &'a HashSet<LayerId>,
        merge_top_groups: bool,
        out: Vec<Entry>,
    }
    fn rec(w: &mut Walk<'_>, layers: &[Layer], groups: &mut Vec<(LayerId, String)>, visible: bool, in_selected: bool) {
        if groups.len() > MAX_DEPTH {
            return;
        }
        for l in layers.iter().rev() {
            let visible = visible && l.visible;
            let selected = in_selected || w.selected.contains(&l.id);
            let entry = |groups: &[(LayerId, String)]| Entry { id: l.id, name: l.name.clone(), groups: groups.to_vec(), visible, selected };
            match &l.content {
                LayerContent::Adjustment(_) => {}
                LayerContent::Group(_) => {
                    let children = l.children().unwrap_or(&[]);
                    if children.is_empty() {
                        continue;
                    }
                    if w.merge_top_groups && groups.is_empty() {
                        w.out.push(entry(groups));
                    } else {
                        groups.push((l.id, l.name.clone()));
                        rec(w, children, groups, visible, selected);
                        groups.pop();
                    }
                }
                _ => w.out.push(entry(groups)),
            }
        }
    }
    let mut w = Walk { selected, merge_top_groups: top_groups_as_layers, out: Vec::new() };
    rec(&mut w, &doc.layers, &mut Vec::new(), true, false);
    w.out
}

fn set_visible(doc: &mut Document, id: LayerId, on: bool) {
    if let Some(l) = doc.layer_mut(id) {
        l.visible = on;
    }
}

/// Shows `e` and the groups around it.
fn show(doc: &mut Document, e: &Entry) {
    set_visible(doc, e.id, true);
    for (g, _) in &e.groups {
        set_visible(doc, *g, true);
    }
}

/// The bounds of the pixels `doc` renders with any opacity, inside the canvas.
fn alpha_bounds(doc: &Document) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let _ = photocraft_compose::render_bands(doc, doc.bounds(), 0, |band| -> std::result::Result<(), ()> {
        let width = band.rect.width() as usize;
        if width == 0 {
            return Ok(());
        }
        for (i, rgba) in band.px.iter().enumerate() {
            if rgba[3] > 0.0 {
                let x = band.rect.x0.saturating_add((i % width) as i32);
                let y = band.rect.y0.saturating_add((i / width) as i32);
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x.saturating_add(1)), y1.max(y.saturating_add(1)));
            }
        }
        Ok(())
    });
    if x0 >= x1 || y0 >= y1 { Rect::EMPTY } else { Rect::new(x0, y0, x1, y1) }
}

/// Crops `doc` to `r` when that trims anything.
fn crop_to(doc: &mut Document, r: Rect) -> Result<()> {
    if !r.is_empty() && r != doc.bounds() {
        crate::image_cmds::crop_doc(doc, CMD, r, true, [0.0; 4])?;
    }
    Ok(())
}

// ---------- names ----------

/// The date and time the `{YYYY}`… tokens of a prefix or suffix read.
#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub milli: u32,
}

impl Stamp {
    /// Now, in UTC (the engine has no time zone); the Unix epoch on the web, which has no clock.
    pub fn now() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| i64::try_from(d.as_millis()).unwrap_or(0)).unwrap_or(0);
            Self::from_millis(ms)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Stamp { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0, milli: 0 }
        }
    }

    /// The UTC date and time `ms` milliseconds after the Unix epoch.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_millis(ms: i64) -> Self {
        use chrono::{Datelike, Timelike};
        let t = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().naive_utc();
        Stamp {
            year: t.year(),
            month: t.month(),
            day: t.day(),
            hour: t.hour(),
            minute: t.minute(),
            second: t.second(),
            milli: t.and_utc().timestamp_subsec_millis().min(999),
        }
    }
}

/// `text` with the script's tokens replaced; anything else in braces is kept as typed.
pub fn expand_tokens(text: &str, index: usize, layer: &str, document: &str, at: Stamp) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let Some(close) = after.find('}') else {
            out.push_str(after);
            return out;
        };
        let token = &after[1..close];
        let value = match token {
            "i" => Some(index.to_string()),
            "ii" => Some(format!("{index:02}")),
            "iii" => Some(format!("{index:03}")),
            "iiii" => Some(format!("{index:04}")),
            "ln" => Some(layer.to_string()),
            "dn" => Some(document.to_string()),
            "M" => Some(at.month.to_string()),
            "MM" => Some(format!("{:02}", at.month)),
            "D" => Some(at.day.to_string()),
            "DD" => Some(format!("{:02}", at.day)),
            "YY" => Some(format!("{:02}", at.year.rem_euclid(100))),
            "YYYY" => Some(at.year.to_string()),
            "HH" => Some(format!("{:02}", at.hour)),
            "mm" => Some(format!("{:02}", at.minute)),
            "ss" => Some(format!("{:02}", at.second)),
            "sss" => Some(format!("{:03}", at.milli)),
            _ => None,
        };
        match value {
            Some(v) => out.push_str(&v),
            None => out.push_str(&after[..=close]),
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The script's file-name cleanup: surrounding spaces trimmed, `\ * / ? : " | < >` (and control
/// characters) removed, spaces turned into the delimiter when one is used.
pub fn valid_name(name: &str, delimiter: Option<&str>) -> String {
    let s: String = name.trim().chars().filter(|c| !matches!(c, '\\' | '*' | '/' | '?' | ':' | '"' | '|' | '<' | '>') && !c.is_control()).collect();
    match delimiter {
        Some(d) => s.replace(' ', d),
        None => s,
    }
}

/// A path component every system accepts: no `.`/`..`, no Windows device name.
fn portable(name: String, fallback: &str) -> String {
    let name = name.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() { fallback.to_string() } else { crate::file_cmds::portable_device_name(name) }
}

fn apply_case(s: &str, case: LetterCase) -> String {
    match case {
        LetterCase::Keep => s.to_string(),
        LetterCase::Lower => s.to_lowercase(),
        LetterCase::Upper => s.to_uppercase(),
    }
}

/// The file name of the export `index` (1-based, as the naming counts) of `e`, without folder or
/// extension.
pub fn file_stem(o: &Options, e: &Entry, index: usize, digits: usize, document: &str, at: Stamp) -> String {
    let delimiter = o.delimiter.as_deref();
    let base = match o.naming {
        Naming::IndexDescending | Naming::IndexAscending => format!("{index:0digits$}"),
        Naming::LayerName | Naming::LayerNameKeepExtension | Naming::GroupAndLayerName => {
            let raw = if o.naming == Naming::GroupAndLayerName {
                e.groups.iter().map(|(_, g)| g.as_str()).chain(std::iter::once(e.name.as_str())).collect::<Vec<_>>().join(" ")
            } else {
                e.name.clone()
            };
            let mut name = valid_name(&raw, delimiter);
            if o.naming == Naming::LayerName
                && let Some(dot) = name.find('.')
            {
                name.truncate(dot);
            }
            if name.is_empty() { "Layer".to_string() } else { name }
        }
    };
    let prefix = expand_tokens(&o.prefix, index, &e.name, document, at);
    let suffix = expand_tokens(&o.suffix, index, &e.name, document, at);
    let name = valid_name(&format!("{prefix}{base}{suffix}"), delimiter);
    portable(apply_case(&name, o.letter_case), "Layer")
}

/// The folder `e` is written to: the destination, under its groups with Groups as Folders, or
/// under its top group with Top Groups as Folders.
pub fn folder(o: &Options, e: &Entry) -> String {
    let delimiter = o.delimiter.as_deref();
    let groups: &[(LayerId, String)] = if o.groups_as_folders {
        &e.groups
    } else if o.top_groups_as_folders {
        e.groups.get(..1).unwrap_or(&[])
    } else {
        &[]
    };
    groups.iter().fold(o.destination.clone(), |dir, (_, g)| join(&dir, &portable(valid_name(g, delimiter), "Group")))
}

#[cfg(not(target_arch = "wasm32"))]
fn exists(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

#[cfg(target_arch = "wasm32")]
fn exists(_path: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn make_folder(dir: &str) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("can't create the folder {dir}: {e}")))
}

#[cfg(target_arch = "wasm32")]
fn make_folder(dir: &str) -> Result<()> {
    Err(EngineError::Other(format!("can't create {dir}: no file system on the web")))
}

/// A path for `stem.ext` in `dir` that neither an existing file (unless overwriting) nor an
/// earlier file of this export (`taken`, compared without case) has: `stem`, then `stem-001`…
fn unique_path(dir: &str, stem: &str, ext: &str, overwrite: bool, taken: &HashSet<String>) -> Option<String> {
    let free = |p: &String| !taken.contains(&p.to_lowercase()) && (overwrite || !exists(p));
    let first = join(dir, &format!("{stem}.{ext}"));
    if free(&first) {
        return Some(first);
    }
    (1..=MAX_UNIQUE).map(|i| join(dir, &format!("{stem}-{i:03}.{ext}"))).find(free)
}

// ---------- writing ----------

fn matte_color(m: Matte, fg: Color, bg: Color) -> Color {
    match m {
        Matte::White => Color::WHITE,
        Matte::Black => Color::BLACK,
        Matte::Gray => Color::rgb(127.0 / 255.0, 127.0 / 255.0, 127.0 / 255.0),
        Matte::Background => bg,
        Matte::Foreground => fg,
    }
}

fn hex(c: Color) -> String {
    let c = c.in_mode(photocraft_color::ColorMode::Rgb);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.c[0]), b(c.c[1]), b(c.c[2]))
}

/// Scale (percent of the size) and padding (pixels on every side), through Image Size and Canvas
/// Size.
fn modify(doc: Document, o: &Options) -> Result<Document> {
    if (o.scale - 100.0).abs() < 1e-9 && o.padding == 0 {
        return Ok(doc);
    }
    let mut t = Session::new();
    t.add_document(doc, None);
    let size = |t: &Session| t.active().map(|d| (f64::from(d.doc.size.width), f64::from(d.doc.size.height))).ok_or(EngineError::NoDocument);
    if (o.scale - 100.0).abs() >= 1e-9 {
        let (w, h) = size(&t)?;
        let k = o.scale / 100.0;
        let (nw, nh) = ((w * k).round().max(1.0), (h * k).round().max(1.0));
        if nw > MAX_SIDE || nh > MAX_SIDE {
            return Err(bad(format!("scaled to {}%, the image would be {nw}x{nh}px, over {MAX_SIDE}px", o.scale)));
        }
        t.execute("image.imageSize", json!({"width": nw, "height": nh, "resample": "bicubicSharper"}))?;
    }
    if o.padding > 0 {
        let (w, h) = size(&t)?;
        let pad = f64::from(o.padding) * 2.0;
        if w + pad > MAX_SIDE || h + pad > MAX_SIDE {
            return Err(bad(format!("with {}px padding the image would be over {MAX_SIDE}px", o.padding)));
        }
        t.execute("image.canvasSize", json!({"width": w + pad, "height": h + pad, "anchor": "center", "extensionColor": "transparent"}))?;
    }
    t.active().map(|d| (*d.doc).clone()).ok_or(EngineError::NoDocument)
}

/// The bytes of `doc` as `ft`.
fn encode_export(doc: Document, ft: &FileType, fg: Color, bg: Color) -> Result<Vec<u8>> {
    match *ft {
        FileType::Png24 { transparency, matte, interlaced } | FileType::Png8 { transparency, matte, interlaced, .. } => {
            let mut p = json!({
                "path": "export.png",
                "transparency": transparency,
                "matte": if transparency { "none".to_string() } else { hex(matte_color(matte, fg, bg)) },
                "interlaced": interlaced,
            });
            if let FileType::Png8 { palette, colors, dither, dither_amount, .. } = *ft {
                p["format"] = json!("png8");
                p["palette"] = json!(palette);
                p["colors"] = json!(colors);
                p["dither"] = json!(dither);
                p["ditherAmount"] = json!(dither_amount);
            } else {
                p["format"] = json!("png24");
            }
            let mut t = Session::new();
            t.add_document(doc, None);
            let mut bytes = None;
            crate::web_cmds::save_for_web_with_writer(&mut t, &p, &mut |_, b| {
                bytes = Some(b.to_vec());
                Ok(())
            })?;
            bytes.ok_or_else(|| EngineError::Other("Save for Web wrote no image".into()))
        }
        _ => {
            let mut doc = doc;
            if let FileType::Jpg { matte, .. } = *ft {
                // JPEG has no transparency: the image goes over the matte colour.
                let color = matte_color(matte, fg, bg).in_mode(doc.mode);
                doc.layers.insert(0, Layer::new("Matte", LayerContent::Fill(Fill::Solid(color))));
            }
            // One flat layer, as the script saves (no layers in TIFF, PDF or PSD).
            let fmt = doc.pixel_format();
            let px = flattened_checked(&doc, fmt, CMD)?;
            doc.layers = vec![Layer::new("Background", LayerContent::Raster(px))].into();
            let save = match *ft {
                FileType::Jpg { quality, format, .. } => {
                    SaveOpts { quality: Some((f64::from(quality) * 12.0 / 100.0).round()), jpeg_format: Some(format), ..SaveOpts::default() }
                }
                FileType::Tif { compression, transparency } => {
                    SaveOpts { tiff_compression: Some(compression), tiff_transparency: Some(transparency), ..SaveOpts::default() }
                }
                FileType::Tga { bits } => SaveOpts { tga_bits: Some(bits), ..SaveOpts::default() },
                _ => SaveOpts::default(),
            };
            Ok(encode(&doc, ft.extension(), save)?.0)
        }
    }
}

// ---------- the command ----------

/// WL Tools › Export Layers To Files (Fast)… on the active document.
pub fn export_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let o = Options::from_params(p)?;
    let r = export_layers_at(s, &o, Stamp::now())?;
    // The dialog opens with the settings of the last export, as the script remembers them.
    let settings = p.clone();
    s.prefs.edit(|prefs| {
        prefs.dialogs.insert(CMD.to_string(), settings);
    });
    Ok(r)
}

pub fn export_layers_at(s: &Session, o: &Options, at: Stamp) -> Result<Value> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let doc: Document = (*st.doc).clone();
    let selected: HashSet<LayerId> = st.selected_layers().iter().copied().collect();
    // The script's {dn}: the document name up to its first dot.
    let document = doc.name.split('.').next().unwrap_or_default().to_string();
    let rgb = |c: [f32; 4]| Color::rgb(c[0], c[1], c[2]);
    let (fg, bg) = (rgb(s.tools.foreground), rgb(s.tools.background));

    let all = collect(&doc, o.top_groups_as_layers, &selected);
    let list: Vec<&Entry> = all.iter().filter(|e| (!o.visible_only || e.visible) && (o.target == Target::All || e.selected)).collect();
    let count = if o.background { list.len().saturating_sub(1) } else { list.len() };
    let start = usize::from(o.foreground);
    if count <= start {
        let why = match o.target {
            Target::Selected => "no layers to export: select the layers or groups to export",
            Target::All => "no layers to export",
        };
        return Err(EngineError::Other(why.into()));
    }

    let mut base = doc.clone();
    if o.trim == Trim::Combined {
        let mut together = base.clone();
        for e in list.iter().take(count) {
            show(&mut together, e);
        }
        let r = alpha_bounds(&together);
        crop_to(&mut base, r)?;
    }
    // The exported layers are hidden; the rest of the document stays as it is.
    for e in list.iter().take(count) {
        set_visible(&mut base, e.id, false);
    }
    let background = if o.background { list.get(count).copied() } else { None };
    let foreground = if o.foreground { list.first().copied() } else { None };
    for e in background.iter().chain(foreground.iter()) {
        show(&mut base, e);
    }

    let digits = count.to_string().len();
    let (mut files, mut skipped, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    let mut taken: HashSet<String> = HashSet::new();
    let skip = |e: &Entry, reason: &str| json!({"layer": e.id.0, "name": e.name, "reason": reason});
    for (i, e) in list.iter().enumerate().take(count).skip(start) {
        if let Some(prefix) = &o.ignore_prefix
            && e.name.starts_with(prefix.as_str())
        {
            skipped.push(skip(e, "its name starts with the ignore prefix"));
            continue;
        }
        let index = if o.naming == Naming::IndexDescending { i + 1 } else { count - i };
        let mut one = base.clone();
        show(&mut one, e);
        let trimmed = match o.trim {
            Trim::Layer => {
                // The layer's own pixels, without the foreground or background layer.
                let mut alone = one.clone();
                for other in background.iter().chain(foreground.iter()) {
                    set_visible(&mut alone, other.id, false);
                }
                let r = alpha_bounds(&alone);
                if r.is_empty() {
                    skipped.push(skip(e, "the layer is empty"));
                    continue;
                }
                crop_to(&mut one, r)
            }
            Trim::Transparent => {
                let r = alpha_bounds(&one);
                crop_to(&mut one, r)
            }
            Trim::None | Trim::Combined => Ok(()),
        };
        let stem = file_stem(o, e, index, digits, &document, at);
        let dir = folder(o, e);
        let ext = apply_case(o.file_type.extension(), o.letter_case);
        let result = trimmed.and_then(|()| {
            let out = unique_path(&dir, &stem, &ext, o.overwrite, &taken)
                .ok_or_else(|| EngineError::Other(format!("{stem}.{ext}: more than {MAX_UNIQUE} files of that name in {dir}")))?;
            let bytes = encode_export(modify(one, o)?, &o.file_type, fg, bg)?;
            if dir != o.destination || !exists(&dir) {
                make_folder(&dir)?;
            }
            write_file(&out, &bytes)?;
            Ok(out)
        });
        match result {
            Ok(out) => {
                taken.insert(out.to_lowercase());
                files.push(out);
            }
            Err(err) => errors.push(json!({"layer": e.id.0, "name": e.name, "error": err.to_string()})),
        }
    }
    Ok(json!({"files": files, "skipped": skipped, "errors": errors}))
}

const PARAMS: &str = r##"{"destination":folder,"target":"all|selected"="all" (selected: the selected layers and the layers in selected groups),"visibleOnly":bool=false,"ignoreLayers":bool=false,"ignorePrefix":str="!" (with ignoreLayers: skip layers whose name starts with it),"naming":"layerName|layerNameKeepExtension|groupAndLayerName|indexDescending|indexAscending"="layerName" (layerName drops everything from the first dot),"useDelimiter":bool=false,"delimiter":str="_" (replaces spaces),"letterCase":"keep|lower|upper"="keep","prefix":str="","suffix":str="" (tokens {i} {ii} {iii} {iiii} index, {ln} layer name, {dn} document name, {YYYY} {YY} {MM} {M} {DD} {D} {HH} {mm} {ss} {sss} UTC date and time),"overwrite":bool=false (else name-001…),"groupsAsFolders":bool=false,"topGroupsAsFolders":bool=false,"topGroupsAsLayers":bool=false (each top-level group is exported as one layer),"foreground":bool=false (the top layer shows in every file),"background":bool=false (the bottom layer shows in every file),"trim":"none|layer|transparent|combined"="none","padding":0..10000=0 (px on every side),"scale":1..1000=100 (percent),"fileType":"png24|png8|jpg|tif|pdf|tga|bmp|psd"="png24","png24Transparency":bool=true,"png24Matte":"white|black|gray|background|foreground"="white" (without transparency),"png24Interlaced":bool=false,"png8ColorReduction":"perceptual|selective|adaptive|restrictive|systemMac|systemWindows"="perceptual","png8Colors":2..256=256,"png8Dither":"none|diffusion|pattern|noise"="none","png8DitherAmount":0..100=100,"png8Transparency":bool=true,"png8Matte":"white|black|gray|background|foreground"="white","png8Interlaced":bool=false,"jpgQuality":0..100=100,"jpgMatte":"white|black|gray|background|foreground"="white","jpgFormat":"baseline|optimized|progressive"="baseline","tifCompression":"none|lzw|zip"="lzw","tifTransparency":bool=true,"tgaBits":24|32=32} → {"files":[path],"skipped":[{"layer","name","reason"}],"errors":[{"layer","name","error"}]} (one file per layer, groups' layers included, adjustment layers keep applying; TIFF, PDF and PSD are written flat)"##;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "wl.exportLayersToFiles",
            label: "Export Layers To Files (Fast)…",
            menu: &["WL Tools"],
            shortcut: None,
            params: PARAMS,
            enabled: crate::file_cmds::native_doc,
            run: export_layers,
            journal: false,
        },
        // The name of the Photoshop script it replaces, for scripts and agents.
        CommandSpec {
            id: "file.scripts.exportLayersToFilesFast",
            label: "Export Layers To Files (Fast)…",
            menu: &[],
            shortcut: None,
            params: PARAMS,
            enabled: crate::file_cmds::native_doc,
            run: export_layers,
            journal: false,
        },
    ]
}

#[cfg(test)]
mod tests;

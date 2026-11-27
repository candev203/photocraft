use super::*;
use photocraft_color::{ColorMode, SampleType};
use photocraft_doc::{Adjustment, Size, Surface};

const W: u32 = 20;
const H: u32 = 10;

/// A pixel layer with an opaque `rgb` rectangle at `r`, transparent elsewhere.
fn rect_layer(name: &str, r: Rect, rgb: [f32; 3]) -> Layer {
    let doc = Document::new("x", Size::new(W, H), ColorMode::Rgb, SampleType::U8);
    let fmt = doc.pixel_format();
    let n = fmt.channels();
    let mut data = Vec::new();
    for _ in 0..(r.width() * r.height()) {
        let mut px = vec![0.0; n];
        photocraft_raster::from_rgba_into(&fmt, [rgb[0], rgb[1], rgb[2], 1.0], &mut px);
        data.extend(px);
    }
    let mut s = Surface::new(fmt);
    s.write_region(r, &data);
    Layer::new(name, LayerContent::Raster(s))
}

/// Bottom to top: Background (white), group "Shapes" { "Red" 2x2, "Blue.png" 4x3 }, an Invert
/// adjustment (hidden), "Hidden" (hidden).
fn sample() -> Document {
    let mut doc = Document::with_background("Poster.v2.psd", Size::new(W, H), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    let red = rect_layer("Red", Rect::new(1, 1, 3, 3), [1.0, 0.0, 0.0]);
    let blue = rect_layer("Blue.png", Rect::new(10, 2, 14, 5), [0.0, 0.0, 1.0]);
    doc.layers.push(Layer::group("Shapes", vec![red, blue]));
    let mut invert = Layer::new("Invert", LayerContent::Adjustment(Adjustment::Invert));
    invert.visible = false;
    doc.layers.push(invert);
    let mut hidden = rect_layer("Hidden", Rect::new(0, 0, 5, 5), [0.0, 1.0, 0.0]);
    hidden.visible = false;
    doc.layers.push(hidden);
    doc
}

/// [`sample`] with a visible "!Notes" layer on top.
fn with_notes() -> Document {
    let mut doc = sample();
    doc.layers.push(rect_layer("!Notes", Rect::new(15, 5, 18, 8), [0.0, 0.0, 0.0]));
    doc
}

fn session(doc: Document) -> Session {
    let mut s = crate::session();
    s.add_document(doc, None);
    s
}

fn stamp() -> Stamp {
    // 2026-11-06 07:08:09.123 UTC
    Stamp::from_millis(1_793_948_889_123)
}

fn names(r: &Value) -> Vec<String> {
    r["files"].as_array().unwrap().iter().map(|f| std::path::Path::new(f.as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()).collect()
}

fn run(s: &Session, dir: &std::path::Path, extra: Value) -> Value {
    let mut p = json!({"destination": dir.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    export_layers_at(s, &Options::from_params(&p).unwrap(), stamp()).unwrap()
}

fn open(path: &std::path::Path) -> Document {
    crate::file_cmds::import(&path.file_name().unwrap().to_string_lossy(), &std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn bad_params_fail_gracefully() {
    let mut s = session(sample());
    for p in [
        json!({}),
        json!({"destination": ""}),
        json!({"destination": 5}),
        json!({"destination": "/tmp", "fileType": "gif"}),
        json!({"destination": "/tmp", "naming": "random"}),
        json!({"destination": "/tmp", "trim": true}),
        json!({"destination": "/tmp", "scale": 0}),
        json!({"destination": "/tmp", "scale": f64::MAX}),
        json!({"destination": "/tmp", "padding": -1}),
        json!({"destination": "/tmp", "jpgQuality": 101, "fileType": "jpg"}),
        json!({"destination": "/tmp", "png8Colors": 1, "fileType": "png8"}),
        json!({"destination": "/tmp", "tgaBits": 16, "fileType": "tga"}),
        json!({"destination": "/tmp", "overwrite": "yes"}),
        json!({"destination": "/tmp", "prefix": 3}),
    ] {
        assert!(s.execute("wl.exportLayersToFiles", p.clone()).is_err(), "{p}");
        assert!(s.execute("file.scripts.exportLayersToFilesFast", p.clone()).is_err(), "{p}");
    }
    // No document.
    assert!(crate::session().execute("wl.exportLayersToFiles", json!({"destination": "/tmp"})).is_err());
}

#[test]
fn collects_every_layer_top_to_bottom_but_adjustments() {
    let doc = with_notes();
    let all: Vec<String> = collect(&doc, false, &HashSet::new()).into_iter().map(|e| e.name).collect();
    assert_eq!(all, ["!Notes", "Hidden", "Blue.png", "Red", "Background"]);
    let merged: Vec<String> = collect(&doc, true, &HashSet::new()).into_iter().map(|e| e.name).collect();
    assert_eq!(merged, ["!Notes", "Hidden", "Shapes", "Background"]);
    let hidden = collect(&doc, false, &HashSet::new()).into_iter().find(|e| e.name == "Hidden").unwrap();
    assert!(!hidden.visible);
}

#[test]
fn exports_one_png_per_layer_named_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(with_notes());
    let r = run(&s, dir.path(), json!({}));
    assert_eq!(r["errors"], json!([]));
    // "Blue.png" loses its extension; "!Notes" is kept unless ignored.
    assert_eq!(names(&r), ["!Notes.png", "Hidden.png", "Blue.png", "Red.png", "Background.png"]);
    let red = open(&dir.path().join("Red.png"));
    assert_eq!((red.size.width, red.size.height), (W, H));
}

#[test]
fn visible_only_and_ignore_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(with_notes());
    let r = run(&s, dir.path(), json!({"visibleOnly": true, "ignoreLayers": true}));
    assert_eq!(names(&r), ["Blue.png", "Red.png", "Background.png"]);
    assert_eq!(r["skipped"][0]["name"], "!Notes");
}

#[test]
fn trim_each_layer_crops_to_its_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(sample());
    let r = run(&s, dir.path(), json!({"trim": "layer", "visibleOnly": true}));
    assert_eq!(r["errors"], json!([]));
    let blue = open(&dir.path().join("Blue.png"));
    assert_eq!((blue.size.width, blue.size.height), (4, 3));
    let red = open(&dir.path().join("Red.png"));
    assert_eq!((red.size.width, red.size.height), (2, 2));
}

#[test]
fn combined_trim_scale_and_padding() {
    let dir = tempfile::tempdir().unwrap();
    // Red and Blue together span x 1..14, y 1..5: 13x4; doubled 26x8; 2px padding: 30x12.
    let mut doc = sample();
    doc.layers.remove(0);
    let s2 = session(doc);
    let r = run(&s2, dir.path(), json!({"trim": "combined", "visibleOnly": true, "scale": 200, "padding": 2}));
    assert_eq!(r["errors"], json!([]));
    let red = open(&dir.path().join("Red.png"));
    assert_eq!((red.size.width, red.size.height), (30, 12));
}

#[test]
fn index_names_prefix_suffix_case_and_delimiter() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(sample());
    let r = run(
        &s,
        dir.path(),
        json!({"visibleOnly": true, "naming": "indexDescending", "prefix": "{dn} {YYYY}{MM}{DD} ", "suffix": "_{ln}", "letterCase": "lower", "useDelimiter": true, "delimiter": "-"}),
    );
    assert_eq!(names(&r), ["poster-20261106-1_blue.png.png", "poster-20261106-2_red.png", "poster-20261106-3_background.png"]);
    let dir = tempfile::tempdir().unwrap();
    let r = run(&s, dir.path(), json!({"visibleOnly": true, "naming": "indexAscending", "letterCase": "upper"}));
    assert_eq!(names(&r), ["3.PNG", "2.PNG", "1.PNG"]);
}

#[test]
fn group_names_and_folders() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(sample());
    let r = run(&s, dir.path(), json!({"visibleOnly": true, "naming": "groupAndLayerName", "groupsAsFolders": true}));
    assert_eq!(r["errors"], json!([]));
    assert!(dir.path().join("Shapes").join("Shapes Red.png").exists(), "{r}");
    assert!(dir.path().join("Shapes").join("Shapes Blue.png.png").exists(), "{r}");
    assert!(dir.path().join("Background.png").exists());
}

#[test]
fn existing_files_get_a_number_unless_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(sample());
    std::fs::write(dir.path().join("Red.png"), b"old").unwrap();
    let r = run(&s, dir.path(), json!({"visibleOnly": true}));
    assert!(names(&r).contains(&"Red-001.png".to_string()), "{r}");
    assert_eq!(std::fs::read(dir.path().join("Red.png")).unwrap(), b"old");
    let r = run(&s, dir.path(), json!({"visibleOnly": true, "overwrite": true}));
    assert!(names(&r).contains(&"Red.png".to_string()), "{r}");
    assert_ne!(std::fs::read(dir.path().join("Red.png")).unwrap(), b"old");
}

#[test]
fn layers_of_the_same_name_do_not_overwrite_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = Document::new("twins", Size::new(W, H), ColorMode::Rgb, SampleType::U8);
    doc.layers.push(rect_layer("Same", Rect::new(0, 0, 2, 2), [1.0, 0.0, 0.0]));
    doc.layers.push(rect_layer("Same", Rect::new(4, 4, 6, 6), [0.0, 1.0, 0.0]));
    let r = run(&session(doc), dir.path(), json!({"overwrite": true}));
    assert_eq!(names(&r), ["Same.png", "Same-001.png"]);
}

#[test]
fn every_file_type_writes_a_file_that_opens() {
    for ft in ["png24", "png8", "jpg", "tif", "pdf", "tga", "bmp", "psd"] {
        let dir = tempfile::tempdir().unwrap();
        let s = session(sample());
        let r = run(&s, dir.path(), json!({"visibleOnly": true, "fileType": ft, "png24Transparency": false, "png24Matte": "black"}));
        assert_eq!(r["errors"], json!([]), "{ft}: {r}");
        assert_eq!(r["files"].as_array().unwrap().len(), 3, "{ft}");
        for f in r["files"].as_array().unwrap() {
            let bytes = std::fs::read(f.as_str().unwrap()).unwrap();
            assert!(!bytes.is_empty(), "{ft}: {f}");
        }
        if ft != "pdf" {
            let red = r["files"][1].as_str().unwrap();
            let d = open(std::path::Path::new(red));
            assert_eq!((d.size.width, d.size.height), (W, H), "{ft}");
        }
    }
}

#[test]
fn jpg_goes_over_the_matte() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = Document::new("m", Size::new(4, 4), ColorMode::Rgb, SampleType::U8);
    doc.layers.push(rect_layer("Dot", Rect::new(0, 0, 1, 1), [1.0, 0.0, 0.0]));
    let r = run(&session(doc), dir.path(), json!({"fileType": "jpg", "jpgMatte": "black"}));
    let d = open(std::path::Path::new(r["files"][0].as_str().unwrap()));
    let px = photocraft_compose::flatten(&d);
    // A transparent corner is black, not white.
    let corner = px.px[px.px.len() - 1];
    assert!(corner[0] < 0.1 && corner[1] < 0.1 && corner[2] < 0.1, "{corner:?}");
}

#[test]
fn foreground_and_background_layers_show_in_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let s = session(sample());
    let r = run(&s, dir.path(), json!({"visibleOnly": true, "background": true}));
    // The bottom layer is not exported on its own.
    assert_eq!(names(&r), ["Blue.png", "Red.png"]);
    let blue = photocraft_compose::flatten(&open(&dir.path().join("Blue.png")));
    let corner = blue.px[0];
    assert!(corner[3] > 0.99 && corner[0] > 0.9, "the white background shows: {corner:?}");
}

#[test]
fn selected_target_exports_the_selected_groups_layers() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample();
    let group = doc.layers.iter().find(|l| l.name == "Shapes").unwrap().id;
    let mut s = session(doc);
    s.execute("layer.select", json!({"layer": group.0})).unwrap();
    let r = run(&s, dir.path(), json!({"target": "selected"}));
    assert_eq!(names(&r), ["Blue.png", "Red.png"]);
}

#[test]
fn tokens_and_names() {
    let at = stamp();
    assert_eq!(expand_tokens("{i}-{ii}-{iii}-{iiii}", 7, "L", "D", at), "7-07-007-0007");
    assert_eq!(expand_tokens("{YY}{M}{D} {HH}:{mm}:{ss}.{sss} {x} {", 1, "L", "D", at), "26116 07:08:09.123 {x} {");
    assert_eq!(valid_name("  a/b:c*?\"<>| d ", Some("_")), "abc_d");
    assert_eq!(valid_name(" keep  spaces ", None), "keep  spaces");
}

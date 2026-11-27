use super::*;
use photocraft_color::{Color, ColorMode, SampleType};
use photocraft_doc::{Document, Size};

fn write_image(dir: &std::path::Path, name: &str, dpi: f32) -> String {
    let mut doc = Document::with_background("img", Size::new(12, 7), ColorMode::Rgb, SampleType::U8, Color::rgba(0.2, 0.6, 0.9, 1.0));
    doc.resolution_dpi = dpi;
    let path = dir.join(name);
    std::fs::write(&path, photocraft_io::export(&doc, name, &Default::default()).unwrap().bytes).unwrap();
    path.to_string_lossy().into_owned()
}

fn reopen(path: &str) -> Document {
    import(&file_name(path), &std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn bad_params_fail_gracefully() {
    let mut s = crate::session();
    for p in [
        json!({}),
        json!({"input": ""}),
        json!({"input": 7}),
        json!({"input": "/nonexistent/photocraft-dpi"}),
        json!({"input": "/tmp", "resolution": 0}),
        json!({"input": "/tmp", "resolution": -5}),
        json!({"input": "/tmp", "resolution": "300"}),
        json!({"input": "/tmp", "resolution": 1e12}),
    ] {
        assert!(s.execute("wl.setDpi", p.clone()).is_err(), "{p}");
        assert!(s.execute("file.scripts.setDpiTo300", p.clone()).is_err(), "{p}");
    }
}

#[test]
fn an_empty_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"not an image").unwrap();
    let e = crate::session().execute("wl.setDpi", json!({"input": dir.path().to_str().unwrap()})).unwrap_err();
    assert!(e.to_string().contains("no JPEG, PNG or TIFF"), "{e}");
}

#[test]
fn sets_300_dpi_in_place_without_resampling() {
    let dir = tempfile::tempdir().unwrap();
    let png = write_image(dir.path(), "a.png", 72.0);
    let jpg = write_image(dir.path(), "b.JPG", 96.0);
    let tif = write_image(dir.path(), "c.tif", 150.0);
    // Other files are left alone.
    let psd = write_image(dir.path(), "d.psd", 72.0);
    let psd_before = std::fs::read(&psd).unwrap();

    let r = crate::session().execute("wl.setDpi", json!({"input": dir.path().to_str().unwrap()})).unwrap();
    assert_eq!(r["errors"], json!([]));
    assert_eq!(r["files"].as_array().unwrap().len(), 3, "{r}");
    for path in [&png, &jpg, &tif] {
        let doc = reopen(path);
        assert_eq!(doc.resolution_dpi, 300.0, "{path}");
        assert_eq!((doc.size.width, doc.size.height), (12, 7), "{path}: pixels are not resampled");
    }
    assert_eq!(std::fs::read(&psd).unwrap(), psd_before);
}

#[test]
fn a_file_already_at_the_resolution_is_not_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let jpg = write_image(dir.path(), "done.jpg", 300.0);
    let before = std::fs::read(&jpg).unwrap();
    let r = crate::session().execute("wl.setDpi", json!({"input": dir.path().to_str().unwrap()})).unwrap();
    assert_eq!(r["files"], json!([]));
    assert_eq!(r["unchanged"], json!([jpg]));
    assert_eq!(std::fs::read(&jpg).unwrap(), before, "the JPEG is not recompressed");
}

#[test]
fn takes_another_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let png = write_image(dir.path(), "a.png", 72.0);
    crate::session().execute("wl.setDpi", json!({"input": dir.path().to_str().unwrap(), "resolution": 600})).unwrap();
    assert_eq!(reopen(&png).resolution_dpi, 600.0);
}

#[test]
fn a_broken_file_is_reported_and_the_rest_still_done() {
    let dir = tempfile::tempdir().unwrap();
    let good = write_image(dir.path(), "good.png", 72.0);
    let broken = dir.path().join("broken.jpg");
    std::fs::write(&broken, b"\xff\xd8 this is not a jpeg").unwrap();
    let r = crate::session().execute("wl.setDpi", json!({"input": dir.path().to_str().unwrap()})).unwrap();
    assert_eq!(r["files"], json!([good]));
    assert_eq!(r["errors"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(std::fs::read(&broken).unwrap(), b"\xff\xd8 this is not a jpeg", "a file that can't be opened is left as it was");
}

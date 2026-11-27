//! Temporary local probe: Move-drag frame cost per visible layer of a real PSD.
//! cargo run --release -p photocraft-ui-egui --example drag_psd_bench -- file.psd [--cpu]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Instant;

use photocraft_doc::{Layer, LayerContent, LayerId};
use photocraft_ui_egui::gpu_canvas::GpuCanvas;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn visible(ls: &[Layer], out: &mut Vec<(LayerId, String, bool)>) {
    for l in ls {
        if !l.visible {
            continue;
        }
        let group = matches!(l.content, LayerContent::Group(_));
        out.push((l.id, l.name.clone(), group));
        if let LayerContent::Group(g) = &l.content {
            visible(&g.children, out);
        }
    }
}

fn solo(layers: &mut [Layer], ids: &[LayerId]) {
    fn has(l: &Layer, id: LayerId) -> bool {
        l.id == id || matches!(&l.content, LayerContent::Group(g) if g.children.iter().any(|c| has(c, id)))
    }
    for l in layers {
        if ids.contains(&l.id) {
            l.clipped = false;
            continue;
        }
        match &mut l.content {
            LayerContent::Group(g) if g.children.iter().any(|c| ids.iter().any(|&id| has(c, id))) => solo(&mut g.children, ids),
            _ => l.visible = false,
        }
    }
}

fn above(layers: &[Layer], top: LayerId, out: &mut Vec<LayerId>) -> bool {
    for (i, l) in layers.iter().enumerate() {
        let inner = matches!(&l.content, LayerContent::Group(g) if above(&g.children, top, out));
        if l.id == top || inner {
            out.extend(layers[i + 1..].iter().filter(|l| !matches!(l.content, LayerContent::Adjustment(_))).map(|l| l.id));
            return true;
        }
    }
    false
}

fn set_visible(layers: &mut [Layer], ids: &[LayerId], on: bool) {
    for l in layers {
        if ids.contains(&l.id) {
            l.visible = on;
        } else if let LayerContent::Group(g) = &mut l.content {
            set_visible(&mut g.children, ids, on);
        }
    }
}

fn only(layers: &mut [Layer], ids: &[LayerId]) {
    for l in layers {
        if ids.contains(&l.id) {
            continue;
        }
        match &mut l.content {
            LayerContent::Group(g) if g.children.iter().any(|c| ids.contains(&c.id)) => only(&mut g.children, ids),
            _ => l.visible = false,
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let cpu = args.iter().any(|a| a == "--cpu");
    let bytes = std::fs::read(path).unwrap();
    let t = Instant::now();
    let doc = photocraft_io::import(path, &bytes).unwrap().document;
    eprintln!("open {:.0} ms, {}x{}", ms(t), doc.size.width, doc.size.height);
    let gpu = if cpu {
        None
    } else {
        let setup = photocraft_ui_egui::gpu_canvas::wgpu_setup();
        let rs = egui_kittest::wgpu::create_render_state(setup, Default::default());
        eprintln!("adapter: {}", rs.adapter.get_info().name);
        Some((GpuCanvas::new(&rs), rs))
    };
    let refresh = |d: &photocraft_doc::Document, r: Option<photocraft_geom::Rect>| {
        let t = Instant::now();
        match &gpu {
            Some((g, rs)) => {
                g.refresh(doc.id.0, d, r, None);
                let _ = rs.device.poll(eframe::wgpu::PollType::Wait { submission_index: None, timeout: None });
            }
            None => {
                std::hint::black_box(photocraft_compose::render(d, r.unwrap_or(d.bounds())));
            }
        }
        ms(t)
    };
    eprintln!("first full composite {:.1} ms", refresh(&doc, None));
    let mut ids = Vec::new();
    visible(&doc.layers, &mut ids);

    if args.iter().any(|a| a == "--clip") {
        fn walk(ls: &[Layer], d: usize) {
            for (i, l) in ls.iter().enumerate() {
                let base = ls.get(i + 1).is_some_and(|n| n.clipped);
                if l.visible && (l.clipped || base || matches!(l.content, LayerContent::Group(_))) {
                    println!("{}{} {:?} clipped={} base_of_clip={} blend={:?}", "  ".repeat(d), l.id.0, l.name, l.clipped, base, l.blend);
                }
                if let LayerContent::Group(g) = &l.content {
                    walk(&g.children, d + 1);
                }
            }
        }
        walk(&doc.layers, 0);
        return;
    }
    if args.iter().any(|a| a == "--lift") {
        let rect = doc.bounds();
        println!("{:>8} {:>8} {:>8} {:>8}  layer (lift start: base gpu / solo cpu / above cpu)", "total", "base", "solo", "above");
        let mut rows = Vec::new();
        for (id, name, group) in &ids {
            let mut ab = Vec::new();
            above(&doc.layers, *id, &mut ab);
            let t = Instant::now();
            let mut base = doc.clone();
            set_visible(&mut base.layers, &ab, false);
            set_visible(&mut base.layers, &[*id], false);
            let c_base = {
                let r = refresh(&base, None);
                r + ms(t) - ms(t) // gpu refresh time
            };
            let t = Instant::now();
            let mut so = doc.clone();
            solo(&mut so.layers, &[*id]);
            std::hint::black_box(photocraft_compose::render(&so, rect));
            let c_solo = ms(t);
            let t = Instant::now();
            let mut up = doc.clone();
            only(&mut up.layers, &ab);
            std::hint::black_box(photocraft_compose::render(&up, rect));
            let c_above = ms(t);
            refresh(&doc, None);
            rows.push((c_base + c_solo + c_above, c_base, c_solo, c_above, name.clone(), *group, id.0));
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (t, b, s, a, name, group, id) in rows.iter().take(25) {
            println!("{t:8.1} {b:8.1} {s:8.1} {a:8.1}  {id} {}{name}", if *group { "[G] " } else { "" });
        }
        return;
    }
    let all = photocraft_geom::Rect::new(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
    let mut rows = Vec::new();
    for (id, name, group) in ids {
        let Some(was) = doc.layer(id).and_then(|l| photocraft_compose::change_bounds(l, all)) else { continue };
        let (mut mv, mut comp, mut worst) = (0.0, 0.0, 0.0f64);
        let n = 10;
        for i in 1..=n {
            let (d, prev) = (3 * i + 1, 3 * i - 2);
            let t = Instant::now();
            let Ok(shown) = photocraft_engine::layer_multi_cmds::moved(&doc, &[id], d, d / 2) else { break };
            let m = ms(t);
            let damage = was.translate(prev, prev / 2).union(&was.translate(d, d / 2)).inflate(1).intersect(&doc.bounds());
            let c = refresh(&shown, Some(damage));
            mv += m;
            comp += c;
            worst = worst.max(m + c);
        }
        refresh(&doc, None);
        rows.push((mv / n as f64 + comp / n as f64, mv / n as f64, comp / n as f64, worst, id.0, name, group));
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    if let Some((g, rs)) = &gpu {
        for r in rows.iter().take(6) {
            let id = LayerId(r.4);
            let was = doc.layer(id).and_then(|l| photocraft_compose::change_bounds(l, all)).unwrap();
            let shown = photocraft_engine::layer_multi_cmds::moved(&doc, &[id], 40, 20).unwrap();
            let damage = was.translate(37, 18).union(&was.translate(40, 20)).inflate(1).intersect(&doc.bounds());
            let x = g.refresh(doc.id.0, &shown, Some(damage), None);
            let _ = rs.device.poll(eframe::wgpu::PollType::Wait { submission_index: None, timeout: None });
            eprintln!(
                "{} {:?} damage {:?}: kind {} px {} composite {:.1} upload {:.1} uploads {}",
                r.4, r.5, damage, x.kind, x.px, x.composite_ms, x.upload_ms, x.uploads
            );
            g.refresh(doc.id.0, &doc, None, None);
        }
    }
    println!("{:>8} {:>8} {:>9} {:>8}  layer", "frame", "moved", "composite", "worst");
    for (f, m, c, w, id, name, group) in rows.iter().take(25) {
        println!("{f:8.1} {m:8.1} {c:9.1} {w:8.1}  {id} {}{name}", if *group { "[G] " } else { "" });
    }
}

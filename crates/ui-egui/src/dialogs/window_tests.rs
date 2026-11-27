//! Dialogs in OS windows of their own (`dialog_window`). A stand-in for the window system runs
//! each native window's frame on the harness's context with its own input, as eframe does.

use super::*;
use egui::{Event, Key, Modifiers, Pos2, Rect, ViewportId, pos2, vec2};
use egui_kittest::Harness;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// Where the main window's content sits on the desktop, and its size.
const ORIGIN: Pos2 = pos2(200.0, 100.0);
const MAIN: egui::Vec2 = egui::vec2(1400.0, 900.0);

/// A native window's last builder: inner size, position and title.
type Builder = (Option<egui::Vec2>, Option<Pos2>, Option<String>);

#[derive(Default)]
struct Host {
    /// Each native window's last builder: inner size, position and title.
    windows: HashMap<ViewportId, Builder>,
    /// Events for a window's next frame.
    events: HashMap<ViewportId, Vec<Event>>,
    time: f64,
}

impl Host {
    fn infos(&self) -> egui::ViewportIdMap<egui::ViewportInfo> {
        let main = egui::ViewportInfo {
            inner_rect: Some(Rect::from_min_size(ORIGIN, MAIN)),
            outer_rect: Some(Rect::from_min_size(ORIGIN, MAIN)),
            monitor_size: Some(vec2(1920.0, 1080.0)),
            native_pixels_per_point: Some(1.0),
            ..Default::default()
        };
        let window = |(size, at): (Option<egui::Vec2>, Option<Pos2>)| egui::ViewportInfo {
            outer_rect: Some(Rect::from_min_size(at.unwrap_or_default(), size.unwrap_or(vec2(300.0, 200.0)))),
            native_pixels_per_point: Some(1.0),
            focused: Some(true),
            ..Default::default()
        };
        std::iter::once((ViewportId::ROOT, main)).chain(self.windows.iter().map(|(id, (size, at, _))| (*id, window((*size, *at))))).collect()
    }

    fn render(host: &RefCell<Self>, ctx: &egui::Context, mut viewport: egui::ImmediateViewport<'_>) {
        let id = viewport.ids.this;
        let input = {
            let mut host = host.borrow_mut();
            let b = &viewport.builder;
            host.windows.insert(id, (b.inner_size, b.position, b.title.clone()));
            egui::RawInput {
                viewport_id: id,
                viewports: host.infos(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, b.inner_size.unwrap_or(vec2(300.0, 200.0)))),
                events: host.events.remove(&id).unwrap_or_default(),
                focused: true,
                time: Some(host.time),
                ..Default::default()
            }
        };
        let mut full = ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui));
        full.textures_delta.clear();
    }
}

struct Desktop {
    h: Harness<'static, PhotocraftApp>,
    host: Rc<RefCell<Host>>,
}

impl Desktop {
    fn new() -> Self {
        let host = Rc::new(RefCell::new(Host::default()));
        let shared = host.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, viewport| Host::render(&shared, ctx, viewport));
        let mut ready = false;
        let app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        let h = Harness::builder().with_size(MAIN).with_step_dt(1.0 / 60.0).build_ui_state(
            move |ui, app: &mut PhotocraftApp| {
                if !ready {
                    PhotocraftApp::setup_context(ui.ctx(), app.ui.theme);
                    ui.ctx().set_embed_viewports(false);
                    ready = true;
                    return;
                }
                egui::CentralPanel::default().show(ui, |_| {});
                show(app, ui.ctx());
            },
            app,
        );
        let mut desktop = Self { h, host };
        desktop.steps(2);
        desktop
    }

    fn steps(&mut self, n: usize) {
        for _ in 0..n {
            let infos = {
                let mut host = self.host.borrow_mut();
                host.time += 1.0 / 60.0;
                host.infos()
            };
            self.h.input_mut().viewports = infos;
            self.h.step();
        }
    }

    fn open(&mut self, message: &str) -> (u64, ViewportId) {
        let mut fields = Fields::new();
        fields.insert("message".into(), json!(message));
        let id = self.h.state_mut().ui.open_dialog(DialogKind::Error, fields);
        self.steps(4);
        (id, ViewportId::from_hash_of(("dialog-window", id)))
    }

    fn window(&self, viewport: ViewportId) -> Option<Builder> {
        self.host.borrow().windows.get(&viewport).cloned()
    }

    fn escape(&mut self, viewport: ViewportId) {
        let event = |pressed| Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        self.host.borrow_mut().events.insert(viewport, vec![event(true), event(false)]);
        self.steps(3);
    }

    fn open_dialogs(&self) -> Vec<u64> {
        self.h.state().ui.dialogs.iter().map(|d| d.id).collect()
    }
}

#[test]
fn on_the_desktop_every_dialog_is_a_window_of_its_own_fitted_and_centred_over_the_main_window() {
    let mut desk = Desktop::new();
    let (first, window) = desk.open("A long enough message to give the dialog some width");
    let Some((Some(size), Some(at), title)) = desk.window(window) else { panic!("the dialog has a native window with a size and place") };
    assert_eq!(title.as_deref(), Some("Error"), "the title is in the window's title bar");
    // Fitted to the dialog, not the size it opened at.
    assert_ne!(size, vec2(420.0, 240.0));
    assert!(size.x >= 100.0 && size.y >= 40.0 && size.x < MAIN.x && size.y < MAIN.y, "{size:?}");
    let centre = at + size / 2.0;
    let main = Rect::from_min_size(ORIGIN, MAIN).center();
    assert!((centre - main).length() < 2.0, "centred over the main window: {centre:?} vs {main:?}");
    assert!(rects(&desk.h.ctx).is_empty(), "nothing is drawn over the main window");

    // One opened over it is a window of its own too, not a modal hidden behind the first window.
    let (second, over) = desk.open("Second");
    assert_ne!(over, window);
    assert!(desk.window(over).is_some());
    assert!(rects(&desk.h.ctx).is_empty());

    // Esc in the live dialog's window cancels it alone; then the one under it.
    desk.escape(over);
    assert_eq!(desk.open_dialogs(), vec![first]);
    let _ = second;
    desk.escape(window);
    assert!(desk.open_dialogs().is_empty());
}

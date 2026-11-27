//! Menus, dropdowns and popovers over floating panels' own OS windows.
//!
//! In-window menus, option dropdowns, preset pickers and popovers are drawn on `Order::Foreground`
//! inside the main window. A floating panel in its own OS window sits above the main window (a
//! palette stays on top while PhotoCraft is active), so it hid any menu or dropdown opened under
//! it. While a foreground popup is open in the main window, the panels whose OS windows overlap it
//! step behind the main window, and they come back to the top once the popup closes (as soon as
//! PhotoCraft has focus). Meanwhile the main window paints what each lowered window drew in its
//! pass at that window's place, above the main window's content and below the popup, so the panel
//! stays in sight under the menu instead of vanishing. That place keeps the pointer from what is
//! behind it: a click there closes the popup without reaching the canvas. A native menu bar
//! (macOS) draws its top menus outside the window and needs none of this for those menus.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::emath::TSTransform;
use egui::epaint::ClippedShape;
use egui::{Align2, Area, AreaState, Context, Id, LayerId, Order, Pos2, Rect, Sense, Shadow, Shape, Stroke, StrokeKind, ViewportCommand, ViewportId, WindowLevel};

/// egui's layer orders, in the order it paints them (back to front).
const PAINT_ORDER: [Order; 5] = [Order::Background, Order::Middle, Order::Foreground, Order::Tooltip, Order::Debug];

fn menu_id() -> Id {
    Id::unique("photocraft-open-bar-menu")
}

fn lowered_id() -> Id {
    Id::unique("photocraft-palettes-under-menu")
}

fn mirrors_id() -> Id {
    Id::unique("photocraft-palettes-mirrored")
}

/// Foreground areas that are persistent chrome or full-window workspaces rather than popups.
fn ignored_foreground_area(id: Id) -> bool {
    [
        "photocraft-notices",
        "awa-dialog",
        "gallery-dialog",
        "liquify-dialog",
        "select-mask-workspace",
    ]
    .into_iter()
    .any(|name| id == Id::unique(name))
}

/// What a floating panel's own window painted in one pass, in that window's points.
#[derive(Clone)]
struct Mirror {
    shapes: Arc<Vec<ClippedShape>>,
    /// The window's inner rect, desktop points.
    inner: Rect,
}

/// The mirrors taken this frame, by the window's viewport.
type Mirrors = HashMap<ViewportId, Mirror>;

/// Keep what this floating panel's own window has painted in this pass, while a foreground menu
/// or dropdown is open in the main window (or while a previously lowered window is still
/// mirrored), for [`update`] to paint in the main window.
pub(crate) fn capture(ctx: &Context) {
    let viewport = ctx.viewport_id();
    let active = ctx.data(|d| {
        d.get_temp::<Rect>(menu_id()).is_some()
            || d.get_temp::<HashSet<ViewportId>>(lowered_id()).is_some_and(|s| !s.is_empty())
    });
    if viewport == ViewportId::ROOT || !active {
        return;
    }
    let Some(inner) = ctx.input(|i| i.viewport().inner_rect.or(i.viewport().outer_rect)).filter(|r| r.is_finite() && r.is_positive()) else {
        return;
    };
    let layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().collect());
    let layers: Vec<(LayerId, Option<TSTransform>)> = layers.into_iter().map(|layer| (layer, ctx.layer_transform_to_global(layer))).collect();
    let shapes = ctx.graphics(|graphics| {
        let mut shapes = Vec::new();
        for order in PAINT_ORDER {
            for (layer, to_global) in layers.iter().filter(|(layer, _)| layer.order == order) {
                let Some(list) = graphics.get(*layer) else { continue };
                // A paint callback renders with its own window's GPU state; panels draw none.
                for shape in list.all_entries().filter(|s| !matches!(s.shape, Shape::Callback(_))) {
                    let mut shape = shape.clone();
                    if let Some(to_global) = to_global {
                        shape.transform(*to_global);
                    }
                    shapes.push(shape);
                }
            }
        }
        shapes
    });
    let mirror = Mirror { shapes: Arc::new(shapes), inner };
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Mirrors>(mirrors_id()).insert(viewport, mirror));
}

/// Paint `mirror`, taken from the window of `viewport`, at that window's place in the main window,
/// whose inner rect starts at `origin` (desktop points): above the main window's own floating
/// windows and below its menus and dropdowns. Pre-seeding `AreaState` avoids egui's initial sizing
/// pass so clicks on the mirrored panel are absorbed even on the very first frame.
fn show_mirror(ctx: &Context, viewport: ViewportId, mirror: &Mirror, origin: Pos2) {
    let offset = mirror.inner.min - origin;
    let rect = mirror.inner.translate(-origin.to_vec2());
    let id = mirrors_id().with(viewport);
    let layer = LayerId::new(Order::Middle, id);
    ctx.memory_mut(|m| {
        m.areas_mut().set_state(
            layer,
            AreaState { pivot_pos: Some(rect.min), pivot: Align2::LEFT_TOP, size: Some(rect.size()), interactable: true, last_became_visible_at: None },
        );
    });
    Area::new(id)
        .order(Order::Middle)
        .fixed_pos(rect.min)
        .constrain(false)
        .fade_in(false)
        .sense(Sense::CLICK | Sense::DRAG)
        .show(ctx, |ui| {
            ui.allocate_space(rect.size());
        });
    ctx.move_to_top(layer);
    let t = crate::theme::Tokens::get(ctx);
    let bounds = ctx.content_rect();
    let shadow = Shadow { offset: [0, 2], blur: 8, spread: 0, color: t.shadow }.as_shape(rect, 0.0);
    let border = Shape::rect_stroke(rect, 0.0, Stroke::new(1.0, t.card_border), StrokeKind::Outside);
    let shift = TSTransform::from_translation(offset);
    ctx.graphics_mut(|graphics| {
        let list = graphics.entry(layer);
        list.add(bounds, Shape::from(shadow));
        for shape in mirror.shapes.iter() {
            let mut shape = shape.clone();
            shape.transform(shift);
            shape.clip_rect = shape.clip_rect.intersect(rect);
            let index = list.add(shape.clip_rect, Shape::Noop);
            list.mutate_shape(index, |slot| *slot = shape);
        }
        list.add(bounds, border);
    });
}

/// Union of the interactive `Order::Foreground` popups (menus, submenus, dropdowns, pickers,
/// flyouts) actually painted in the main window during this pass.
fn painted_popup_rect(ctx: &Context, scrim: bool) -> Option<Rect> {
    let layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().filter(|l| l.order == Order::Foreground && !ignored_foreground_area(l.id)).collect());
    let candidates: Vec<(LayerId, Rect)> = layers
        .into_iter()
        .filter_map(|layer| {
            let state = AreaState::load(ctx, layer.id).filter(|s| s.interactable)?;
            Some((layer, state.rect()))
        })
        .collect();
    let painted = ctx.graphics(|graphics| {
        candidates
            .into_iter()
            .filter(|(layer, _)| graphics.get(*layer).is_some_and(|list| !list.is_empty()))
            .map(|(_, rect)| rect)
            .reduce(|a, b| a.union(b))
    });
    match (painted, scrim.then(|| ctx.content_rect())) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (a, b) => a.or(b),
    }
}

/// Record the union rect of all open menus, dropdowns and popovers drawn in the main window this
/// pass (`None` while a modal dialog or workspace owns window levels).
pub(crate) fn sync_open_menus(ctx: &Context, blocked: bool, scrim: bool) {
    if ctx.viewport_id() != ViewportId::ROOT {
        return;
    }
    let rect = if blocked { None } else { painted_popup_rect(ctx, scrim) };
    ctx.data_mut(|d| {
        if let Some(r) = rect {
            d.insert_temp(menu_id(), r);
        } else {
            d.remove::<Rect>(menu_id());
        }
    });
}

/// Note open menus from the menu bar; [`sync_open_menus`] refreshes this once the rest of the
/// main window's bars, tool options and popovers have drawn.
pub(crate) fn note_open_menu(ctx: &Context, _open: bool) {
    sync_open_menus(ctx, false, false);
}

/// Whether one of PhotoCraft's windows currently has focus (or the backend reports no focus info).
fn app_focused(ctx: &Context) -> bool {
    ctx.input(|i| {
        let infos = || i.raw.viewports.values();
        i.focused || infos().any(|v| v.focused == Some(true)) || infos().all(|v| v.focused.is_none())
    })
}

/// The windows, of `windows` (outer rects in desktop points), that an open menu at `menu`
/// (desktop points) overlaps. No menu, or a window whose place isn't known, overlaps nothing.
pub(crate) fn overlapped(menu: Option<Rect>, windows: &[(ViewportId, Option<Rect>)]) -> HashSet<ViewportId> {
    let Some(menu) = menu.filter(|m| m.is_finite() && m.is_positive()) else { return HashSet::new() };
    windows.iter().filter(|(_, rect)| rect.is_some_and(|r| r.is_finite() && r.intersects(menu))).map(|(id, _)| *id).collect()
}

/// Send the floating panels' windows (`viewports`) that an open menu or dropdown overlaps behind
/// the main window, painting what they drew this frame at their places, and restore the ones no
/// longer overlapped once PhotoCraft is focused (or a modal opens). Runs after the windows' passes.
pub(crate) fn update(ctx: &Context, viewports: &[ViewportId], modal: bool) {
    let main = ctx.input(|i| i.viewport().inner_rect.or(i.viewport().outer_rect));
    let menu = ctx.data(|d| d.get_temp::<Rect>(menu_id())).zip(main).map(|(menu, window)| menu.translate(window.min.to_vec2()));
    let windows: Vec<(ViewportId, Option<Rect>)> = viewports
        .iter()
        .map(|id| (*id, ctx.input(|i| i.raw.viewports.get(id).and_then(|info| info.outer_rect.or(info.inner_rect)))))
        .collect();
    let now = overlapped(menu, &windows);
    let before: HashSet<ViewportId> =
        ctx.data(|d| d.get_temp::<HashSet<ViewportId>>(lowered_id())).unwrap_or_default().into_iter().filter(|id| viewports.contains(id)).collect();
    for id in now.difference(&before) {
        ctx.send_viewport_cmd_to(*id, ViewportCommand::WindowLevel(WindowLevel::AlwaysOnBottom));
    }
    let can_restore = app_focused(ctx) || modal;
    let restore = if modal { WindowLevel::Normal } else { WindowLevel::AlwaysOnTop };
    let next_lowered = if can_restore {
        let mut restored = false;
        for id in before.difference(&now) {
            ctx.send_viewport_cmd_to(*id, ViewportCommand::WindowLevel(restore));
            restored = true;
        }
        if restored {
            // Keep one transition frame with the mirror painted while the OS asynchronously
            // raises the native window back to the top, then clear the mirror on the next frame.
            ctx.request_repaint();
        }
        now.clone()
    } else {
        // Focus is momentarily between windows or in another app: keep lowered windows tracked
        // (and mirrored) so they are restored to `AlwaysOnTop` as soon as PhotoCraft is active.
        before.union(&now).copied().collect()
    };
    let mirrors: Mirrors = ctx.data_mut(|d| d.remove_temp(mirrors_id())).unwrap_or_default();
    if let Some(origin) = main.map(|r| r.min).filter(|p| p.is_finite()) {
        for id in viewports.iter().filter(|id| now.contains(id) || before.contains(id)) {
            if let Some(mirror) = mirrors.get(id) {
                show_mirror(ctx, *id, mirror, origin);
            }
        }
    }
    ctx.data_mut(|d| d.insert_temp(lowered_id(), next_lowered));
}

#[cfg(test)]
mod tests {
    use egui::{Rect, ViewportId, pos2};

    use super::overlapped;

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(pos2(x0, y0), pos2(x1, y1))
    }

    /// The bar notes where its open menu is drawn, submenus included, and forgets it once closed.
    #[test]
    fn an_open_menu_of_the_bar_is_noted_until_it_closes() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut h = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_max_steps(64).build_eframe(|cc| {
            crate::PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
            let mut app = crate::PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.run("file.new", serde_json::json!({"width": 400, "height": 300})).unwrap();
            app
        });
        h.run_steps(4);
        let noted = |h: &Harness<'_, crate::PhotocraftApp>| h.ctx.data(|d| d.get_temp::<Rect>(super::menu_id()));
        assert_eq!(noted(&h), None, "no menu open");
        let title = h.get_by_label("Image").rect();
        h.get_by_label("Image").click();
        h.run_steps(4);
        let menu = noted(&h).expect("the open Image menu is noted");
        let mode = h.get_by_label("Mode").rect();
        assert!(menu.contains_rect(mode), "{menu:?} holds its first item {mode:?}");
        assert!(menu.top() >= title.top(), "{menu:?} opens below {title:?}");
        h.key_press(egui::Key::Escape);
        h.run_steps(4);
        assert_eq!(noted(&h), None, "closed");
    }

    /// Dropdowns and popovers in the tool options bar (such as Brush symmetry or Move's Auto-Select
    /// target) are also noted while open, whereas toast notices never lower floating panels.
    #[test]
    fn an_options_bar_dropdown_notes_its_popup_and_ignores_notices() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut h = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_max_steps(64).build_eframe(|cc| {
            crate::PhotocraftApp::setup_context(&cc.egui_ctx, crate::theme::ThemeKind::Studio);
            let mut app = crate::PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.ui.theme = crate::theme::ThemeKind::Studio;
            app.run("file.new", serde_json::json!({"width": 400, "height": 300})).unwrap();
            app.ui.tool = crate::state::Tool::Brush;
            app
        });
        h.run_steps(4);
        let noted = |h: &Harness<'_, crate::PhotocraftApp>| h.ctx.data(|d| d.get_temp::<Rect>(super::menu_id()));
        assert_eq!(noted(&h), None, "nothing open initially");

        // A toast notice on Order::Foreground must not count as an open menu/dropdown.
        crate::notices::post(h.state_mut(), "Saved", vec!["Card.psb".into()], false, None);
        h.run_steps(3);
        assert_eq!(noted(&h), None, "toast notices do not lower floating panels");
        h.state_mut().ui.notices.clear();
        h.run_steps(2);

        // Opening an options-bar popup notes its rect even though no top menu-bar menu is open.
        h.get_by_label("Set painting symmetry options").click();
        h.run_steps(4);
        let popup = noted(&h).expect("the options-bar symmetry popup is noted");
        assert!(popup.is_positive(), "{popup:?}");
        h.key_press(egui::Key::Escape);
        h.run_steps(4);
        assert_eq!(noted(&h), None, "closing the options-bar popup clears it");
    }

    /// A panel's own window under the open menu steps behind the main window, which shows what
    /// the window drew at its place (under the menu) and keeps a click there from what is behind,
    /// including on the very first frame.
    #[test]
    fn a_window_under_the_open_menu_stays_in_sight_and_keeps_its_clicks() {
        use egui::{Color32, Context, Event, Id, PointerButton, Pos2, RawInput, Sense, Shape, ViewportBuilder, ViewportCommand, ViewportInfo, WindowLevel};

        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let layers = ViewportId::from_hash_of("layers");
        // Desktop points: the main window, and the Layers window over its top left.
        let main = rect(100.0, 50.0, 1380.0, 850.0);
        let window = rect(110.0, 120.0, 340.0, 520.0);
        let viewports = move || {
            let mut map = egui::ViewportIdMap::default();
            map.insert(ViewportId::ROOT, ViewportInfo { inner_rect: Some(main), outer_rect: Some(main), ..Default::default() });
            map.insert(layers, ViewportInfo { inner_rect: Some(window), outer_rect: Some(window), ..Default::default() });
            map
        };
        Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
            let input = RawInput {
                viewport_id: viewport.ids.this,
                viewports: viewports(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, window.size())),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui)).textures_delta.clear();
        });
        // The bar noted its Image menu open over the Layers window (main window points).
        ctx.data_mut(|d| d.insert_temp(super::menu_id(), rect(120.0, 30.0, 360.0, 500.0)));
        let magenta = Color32::from_rgb(255, 0, 255);
        let mark = rect(20.0, 30.0, 60.0, 40.0);
        let at_its_place = mark.translate(window.min - main.min);
        let (mut mirrored_first_frame, mut clicked_behind, mut lowered_cmd) = (false, false, false);
        for frame in 0..6 {
            let press = |pressed| Event::PointerButton { pos: at_its_place.center(), button: PointerButton::Primary, pressed, modifiers: Default::default() };
            // Click on frame 0..1 (immediately when the mirror first appears) and again on frame 3..4.
            let events = match frame {
                0 | 3 => vec![Event::PointerMoved(at_its_place.center()), press(true)],
                1 | 4 => vec![press(false)],
                _ => Vec::new(),
            };
            let input = RawInput { viewport_id: ViewportId::ROOT, viewports: viewports(), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, main.size())), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                clicked_behind |= ui.interact(ui.max_rect(), Id::unique("canvas"), Sense::click()).clicked();
                ui.ctx().show_viewport_immediate(layers, ViewportBuilder::default(), |ui, _| {
                    ui.painter().rect_filled(mark, 0.0, magenta);
                    super::capture(ui.ctx());
                });
                super::update(ui.ctx(), &[layers], false);
            });
            output.textures_delta.clear();
            let has_mark = output.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.rect == at_its_place && r.fill == magenta));
            if frame == 0 {
                mirrored_first_frame = has_mark;
                lowered_cmd = output
                    .viewport_output
                    .get(&layers)
                    .is_some_and(|v| v.commands.contains(&ViewportCommand::WindowLevel(WindowLevel::AlwaysOnBottom)));
            }
            assert!(has_mark, "frame {frame}: mirrored shapes stay visible");
        }
        assert!(mirrored_first_frame, "what the window drew shows on the very first frame");
        assert!(lowered_cmd, "the window steps behind on the first overlapped frame");
        assert!(!clicked_behind, "clicks there (including frame 0) do not reach what is behind");
    }

    /// Closing a menu during a momentary unfocused frame must not abandon a lowered floating
    /// window at `AlwaysOnBottom`: it stays mirrored until focus returns, then restores `AlwaysOnTop`.
    #[test]
    fn unfocused_menu_close_waits_for_focus_before_restoring_topmost() {
        use egui::{Color32, Context, Pos2, RawInput, Shape, ViewportBuilder, ViewportCommand, ViewportInfo, WindowLevel};

        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let layers = ViewportId::from_hash_of("layers");
        let main = rect(100.0, 50.0, 1380.0, 850.0);
        let window = rect(110.0, 120.0, 340.0, 520.0);
        let viewports = move |focused: bool| {
            let mut map = egui::ViewportIdMap::default();
            map.insert(ViewportId::ROOT, ViewportInfo { inner_rect: Some(main), outer_rect: Some(main), focused: Some(focused), ..Default::default() });
            map.insert(layers, ViewportInfo { inner_rect: Some(window), outer_rect: Some(window), focused: Some(false), ..Default::default() });
            map
        };
        let focused_flag = std::rc::Rc::new(std::cell::Cell::new(true));
        let flag = focused_flag.clone();
        Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
            let input = RawInput {
                viewport_id: viewport.ids.this,
                viewports: viewports(flag.get()),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, window.size())),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui)).textures_delta.clear();
        });
        let cyan = Color32::from_rgb(0, 220, 255);
        let mark = rect(10.0, 10.0, 50.0, 30.0);
        let at_its_place = mark.translate(window.min - main.min);
        let step = |focused: bool| {
            focused_flag.set(focused);
            let input = RawInput {
                viewport_id: ViewportId::ROOT,
                viewports: viewports(focused),
                focused,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, main.size())),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.ctx().show_viewport_immediate(layers, ViewportBuilder::default(), |ui, _| {
                    ui.painter().rect_filled(mark, 0.0, cyan);
                    super::capture(ui.ctx());
                });
                super::update(ui.ctx(), &[layers], false);
            });
            out.textures_delta.clear();
            let cmds = out.viewport_output.get(&layers).map(|v| v.commands.clone()).unwrap_or_default();
            let painted = out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.rect == at_its_place && r.fill == cyan));
            (cmds, painted)
        };

        // Frame 0: menu opens while focused -> lowered and mirrored.
        ctx.data_mut(|d| d.insert_temp(super::menu_id(), rect(120.0, 30.0, 360.0, 500.0)));
        let (cmds, painted) = step(true);
        assert!(cmds.contains(&ViewportCommand::WindowLevel(WindowLevel::AlwaysOnBottom)));
        assert!(painted);

        // Frame 1: menu closes during an unfocused frame -> kept mirrored, not yet restored.
        ctx.data_mut(|d| d.remove::<Rect>(super::menu_id()));
        let (cmds, painted) = step(false);
        assert!(!cmds.contains(&ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop)), "waits for focus: {cmds:?}");
        assert!(painted, "stays visible in main window while still lowered");

        // Frame 2: focus returns -> restored to AlwaysOnTop, with 1 transition mirror frame.
        let (cmds, painted) = step(true);
        assert!(cmds.contains(&ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop)), "restored once focused: {cmds:?}");
        assert!(painted, "transition frame keeps mirror while async HWND_TOPMOST completes");

        // Frame 3: native window is back on top -> mirror is gone.
        let (cmds, painted) = step(true);
        assert!(cmds.is_empty());
        assert!(!painted, "mirror cleared after transition frame");
    }

    #[test]
    fn only_the_windows_under_the_open_menu_step_back() {
        let [layers, color, unknown] = ["layers", "color", "unknown"].map(ViewportId::from_hash_of);
        let windows = [(layers, Some(rect(10.0, 100.0, 300.0, 600.0))), (color, Some(rect(900.0, 100.0, 1200.0, 400.0))), (unknown, None)];
        // The Image menu below its title, over the Layers window only.
        let menu = Some(rect(120.0, 30.0, 360.0, 500.0));
        assert_eq!(overlapped(menu, &windows), [layers].into_iter().collect());
        // A submenu reaching the Color window adds it.
        let wider = menu.map(|m| m.union(rect(360.0, 200.0, 950.0, 380.0)));
        assert_eq!(overlapped(wider, &windows), [layers, color].into_iter().collect());
        // No menu open, or a degenerate rect: every window keeps its level.
        assert!(overlapped(None, &windows).is_empty());
        assert!(overlapped(Some(rect(f32::NAN, 0.0, 10.0, 10.0)), &windows).is_empty());
        assert!(overlapped(Some(rect(50.0, 50.0, 50.0, 50.0)), &windows).is_empty());
    }
}

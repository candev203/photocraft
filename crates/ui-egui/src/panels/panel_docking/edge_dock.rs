//! Outer-edge panel docking across the toolbar/rail chrome and cross-window drop highlights.
//!
//! Two things prevented dragging a panel (such as `Layers`, `Swatches` or Studio's `Properties`)
//! all the way to the left edge from docking like Photoshop:
//! 1. The docked left toolbar sits outside `DockArea`'s rect (and in the right-hand `dock_edge`
//!    layout `DockArea` only occupies the right column), so dragging onto the toolbar or against
//!    the window edge missed `DockArea`'s inner `new_dock_band`.
//! 2. On Windows a floating panel's own OS window stays `AlwaysOnTop` and opaque during a drag,
//!    hiding the drop highlight painted inside the main window.
//!
//! This module extends left/right edge docking across the outer chrome (and in `dock_only` mode),
//! widens outer edge highlights into a translucent Photoshop-style blue merge strip, and mirrors
//! active drop-preview shapes onto overlapping native floating windows.

use std::collections::HashMap;
use std::sync::Arc;

use craft_ui::docking::{Action, Column, DockArea, DropFeedback, DropRequest, Layout, Node, Placement, Side, Target};
use egui::emath::TSTransform;
use egui::epaint::ClippedShape;
use egui::{Color32, Context, Id, LayerId, Order, Pos2, Rangef, Rect, Shape, Ui, ViewportId};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragUnit {
    Tab,
    Group,
    Window,
}

/// How far past the window's outer edge a native window's cursor still snaps to the edge dock.
const OUTER_SLACK: f32 = 32.0;
/// Width of the left-edge drop band in `dock_only` mode (where `DockArea` has no left edge).
const DOCK_ONLY_BAND: f32 = 44.0;
/// Width of the translucent Photoshop-style blue merge glow along a window edge.
const BANNER_GLOW_W: f32 = 14.0;
/// Width of the solid accent spine at the window edge.
const BANNER_SPINE_W: f32 = 4.0;

fn drop_overlay_id() -> Id {
    Id::unique("photocraft-native-drop-overlay")
}

fn native_drag_origins_id() -> Id {
    Id::unique("photocraft-native-drag-origins")
}

fn drop_preview_layer() -> LayerId {
    LayerId::new(Order::Tooltip, super::area_id().with("drop-preview"))
}

fn command_held(ctx: &Context) -> bool {
    ctx.input(|i| i.modifiers.command || i.modifiers.ctrl || i.modifiers.mac_cmd)
}

fn any_command_held(ctx: &Context, viewport: ViewportId) -> bool {
    command_held(ctx) || ctx.input_for(viewport, |i| i.modifiers.command || i.modifiers.ctrl || i.modifiers.mac_cmd)
}

fn any_primary_down(ctx: &Context) -> bool {
    if ctx.input(|i| i.pointer.primary_down()) {
        return true;
    }
    let ids: Vec<ViewportId> = ctx.input(|i| i.raw.viewports.keys().copied().collect());
    ids.into_iter().any(|id| id != ViewportId::ROOT && ctx.input_for(id, |i| i.pointer.primary_down()))
}

/// Check whether `pointer` (main-window points) lies in the left or right outer chrome strip that
/// `DockArea`'s own `workspace` rect does not cover.
fn outer_edge_at(pointer: Pos2, workspace: Rect, work: Rect, dock_only: bool) -> Option<(Edge, f32, f32)> {
    if !pointer.is_finite() || !work.is_finite() || !work.is_positive() {
        return None;
    }
    if pointer.y < work.top() - 16.0 || pointer.y > work.bottom() + 16.0 {
        return None;
    }
    if dock_only {
        if pointer.x >= work.left() - OUTER_SLACK && pointer.x <= work.left() + DOCK_ONLY_BAND {
            return Some((Edge::Left, work.left(), 1.0));
        }
    } else if pointer.x >= work.left() - OUTER_SLACK && pointer.x < workspace.left() {
        return Some((Edge::Left, workspace.left(), 1.0));
    }
    if workspace.is_finite() && pointer.x > workspace.right() && pointer.x <= work.right() + OUTER_SLACK {
        return Some((Edge::Right, workspace.right(), -1.0));
    }
    None
}

fn find_dock(node: &Node<String>, target: Side) -> Option<&[Column<String>]> {
    match node {
        Node::Dock { side, columns } if *side == target => Some(columns.as_slice()),
        Node::Split { first, second, .. } => find_dock(first, target).or_else(|| find_dock(second, target)),
        _ => None,
    }
}

/// Build and validate the docking action that drops `panel` onto `edge` of `full_layout`.
fn dock_action(full_layout: &Layout<String>, edge: Edge, rtl: bool, unit: DragUnit, panel: &str) -> Option<Action<String>> {
    let side = match (edge, rtl) {
        (Edge::Left, false) | (Edge::Right, true) => Side::Start,
        (Edge::Left, true) | (Edge::Right, false) => Side::End,
    };
    let outer_col = full_layout.root.as_ref().and_then(|root| find_dock(root, side)).and_then(|cols| cols.first());
    let to = if let Some(col) = outer_col.filter(|c| c.groups.iter().any(|g| !g.panels.is_empty())) {
        let anchor = col.groups.iter().flat_map(|g| g.panels.iter()).find(|p| p.as_str() != panel)?.clone();
        Target::At { anchor, placement: Placement::Column { after: false } }
    } else {
        Target::NewDock { side }
    };
    let action = match unit {
        DragUnit::Window => Action::MoveWindow { panel: panel.to_owned(), to },
        DragUnit::Group => Action::MoveGroup { panel: panel.to_owned(), to },
        DragUnit::Tab => match to {
            Target::At { anchor, placement } => Action::Move { panel: panel.to_owned(), anchor, placement },
            to => Action::MovePanel { panel: panel.to_owned(), to },
        },
    };
    let mut candidate = full_layout.clone();
    candidate.apply_with_permissions(action.clone(), super::permissions).ok()?;
    (&candidate != full_layout).then_some(action)
}

fn banner_rect(edge_x: f32, ys: Rangef, inward: f32) -> Rect {
    let a = edge_x;
    let b = edge_x + inward * BANNER_GLOW_W;
    Rect::from_x_y_ranges(a.min(b)..=a.max(b), ys)
}

fn paint_edge_banner(ctx: &Context, edge_x: f32, ys: Rangef, inward: f32, accent: Color32) {
    let layer = drop_preview_layer();
    ctx.move_to_top(layer);
    let painter = ctx.layer_painter(layer);
    let glow = banner_rect(edge_x, ys, inward);
    let spine_b = edge_x + inward * BANNER_SPINE_W;
    let spine = Rect::from_x_y_ranges(edge_x.min(spine_b)..=edge_x.max(spine_b), ys);
    painter.rect_filled(glow, 0.0, accent.gamma_multiply(0.30));
    painter.rect_filled(spine, 1.0, accent);
}

pub(super) struct EdgeContext<'a> {
    pub(super) full_layout: &'a Layout<String>,
    pub(super) workspace_rect: Rect,
    pub(super) locked: bool,
    pub(super) dock_only: bool,
}

/// Host drop hook (`DockContent::resolve_drag`) for tab, group, and in-window card drags over the
/// outer left/right chrome strips (such as directly over the left toolbar).
pub(super) fn resolve_host_drag(
    ctx: &Context,
    env: &EdgeContext<'_>,
    request: &DropRequest<'_, String>,
    commands: &mut Vec<(&'static str, Value)>,
) -> Option<DropFeedback> {
    if env.locked || command_held(ctx) {
        return None;
    }
    let work = crate::panels::toolbar_work_rect(ctx);
    let (edge, edge_x, inward) = outer_edge_at(request.pointer, request.workspace, work, env.dock_only)?;
    let unit = if !request.whole_group {
        DragUnit::Tab
    } else if request.floating_rect.is_none() {
        DragUnit::Window
    } else {
        DragUnit::Group
    };
    let action = dock_action(env.full_layout, edge, crate::direction::is_rtl(), unit, request.panel)?;
    let ys = if request.workspace.is_finite() && request.workspace.height() > 0.0 { request.workspace.y_range() } else { work.y_range() };
    if request.released {
        commands.push(("window.panel.layout", json!({"action": action})));
    } else {
        let accent = crate::theme::Tokens::get(ctx).accent;
        paint_edge_banner(ctx, edge_x, ys, inward, accent);
    }
    Some(DropFeedback { preview: Some(banner_rect(edge_x, ys, inward)), insertion: None })
}

fn is_dock_move(action: &Action<String>) -> bool {
    matches!(
        action,
        Action::Move { .. } | Action::MovePanel { .. } | Action::MoveGroup { .. } | Action::MoveColumn { .. } | Action::MoveWindow { .. }
    )
}

/// Handle native floating OS windows (and in-window `group_drop` releases) dragged onto the outer
/// left/right chrome or window edges, which `DockArea`'s inner workspace band does not cover.
pub(super) fn finish_window_edge_drop(
    ctx: &Context,
    env: &EdgeContext<'_>,
    group_drop: Option<(String, Pos2)>,
    actions: &mut Vec<Action<String>>,
) {
    if env.locked {
        ctx.data_mut(|d| d.remove::<HashMap<ViewportId, Pos2>>(native_drag_origins_id()));
        return;
    }
    let workspace_rect = env.workspace_rect;
    let full_layout = env.full_layout;
    let dock_only = env.dock_only;
    let work = crate::panels::toolbar_work_rect(ctx);
    let ys = if workspace_rect.is_finite() && workspace_rect.height() > 0.0 { workspace_rect.y_range() } else { work.y_range() };
    let rtl = crate::direction::is_rtl();
    let accent = crate::theme::Tokens::get(ctx).accent;

    // 1. If `craft-ui` reported an unhandled whole-window release (`group_drop`) in the outer band:
    if !actions.iter().any(is_dock_move)
        && !command_held(ctx)
        && let Some((panel, pointer)) = group_drop
        && let Some((edge, _, _)) = outer_edge_at(pointer, workspace_rect, work, dock_only)
        && let Some(action) = dock_action(full_layout, edge, rtl, DragUnit::Window, &panel)
    {
        actions.retain(|a| !matches!(a, Action::MoveFloating { panel: p, .. } | Action::SetNative { panel: p, .. } if p == &panel));
        actions.push(action);
        ctx.data_mut(|d| d.remove::<HashMap<ViewportId, Pos2>>(native_drag_origins_id()));
        return;
    }

    // 2. Native OS windows dragged live (for hover highlight over outer chrome, and releases just
    //    past the main window's outer edge where `Dest::Desktop` did not emit `group_drop`).
    #[cfg(not(target_arch = "wasm32"))]
    if !ctx.embed_viewports() {
        let Some(main_origin) = ctx.input(|i| i.viewport().inner_rect.or(i.viewport().outer_rect)).map(|r| r.min).filter(|p| p.is_finite()) else {
            return;
        };
        let mut starts = ctx.data(|d| d.get_temp::<HashMap<ViewportId, Pos2>>(native_drag_origins_id())).unwrap_or_default();
        let mut live_ids = Vec::new();
        for window in full_layout.floating.iter().filter(|w| w.id != super::PROPERTIES_WINDOW) {
            let Some(lead) = window.panels().next().cloned() else { continue };
            let vp = DockArea::<String>::window_viewport(super::area_id(), window.id);
            live_ids.push(vp);
            let Some(win_rect) = ctx.input(|i| i.raw.viewports.get(&vp).and_then(|info| info.outer_rect.or(info.inner_rect))).filter(|r| r.is_finite())
            else {
                continue;
            };
            let (pressed, down, released, local_ptr) = ctx.input_for(vp, |i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_released(),
                    i.pointer.latest_pos().or(i.pointer.interact_pos()),
                )
            });
            if pressed || (!starts.contains_key(&vp) && down) {
                starts.insert(vp, win_rect.min);
            }
            let Some(start_origin) = starts.get(&vp).copied() else { continue };
            let moved = win_rect.min.distance(start_origin) >= 2.0;
            if moved && !any_command_held(ctx, vp) && let Some(local) = local_ptr.filter(|p| p.is_finite()) {
                let root_ptr = win_rect.min + local.to_vec2() - main_origin.to_vec2();
                if let Some((edge, edge_x, inward)) = outer_edge_at(root_ptr, workspace_rect, work, dock_only)
                    && let Some(action) = dock_action(full_layout, edge, rtl, DragUnit::Window, &lead)
                {
                    if down && !released {
                        paint_edge_banner(ctx, edge_x, ys, inward, accent);
                    } else if released && !actions.iter().any(is_dock_move) {
                        actions.retain(|a| !matches!(a, Action::MoveFloating { panel: p, .. } | Action::SetNative { panel: p, .. } if p == &lead));
                        actions.push(action);
                    }
                }
            }
            if !down {
                starts.remove(&vp);
            }
        }
        starts.retain(|vp, _| live_ids.contains(vp));
        ctx.data_mut(|d| d.insert_temp(native_drag_origins_id(), starts));
    }
}

/// Widen narrow outer-edge drop lines into a Photoshop-style translucent merge banner and capture
/// all drop-preview shapes in desktop points so overlapping native OS windows paint them too.
pub(super) fn capture_drop_overlay(ctx: &Context, workspace_rect: Rect) {
    let layer = drop_preview_layer();
    let accent = crate::theme::Tokens::get(ctx).accent;
    // Detect whether `craft-ui` painted a thin vertical outer-edge line at workspace left/right.
    let extra_glow: Option<Rect> = ctx.graphics(|graphics| {
        let list = graphics.get(layer)?;
        list.all_entries().find_map(|s| match &s.shape {
            Shape::Rect(r) if r.rect.width() <= 8.0 && r.rect.height() >= 80.0 && workspace_rect.is_finite() => {
                if (r.rect.left() - workspace_rect.left()).abs() <= 8.0 {
                    Some(banner_rect(workspace_rect.left(), r.rect.y_range(), 1.0))
                } else if (r.rect.right() - workspace_rect.right()).abs() <= 8.0 {
                    Some(banner_rect(workspace_rect.right(), r.rect.y_range(), -1.0))
                } else {
                    None
                }
            }
            _ => None,
        })
    });
    if let Some(glow) = extra_glow {
        ctx.layer_painter(layer).rect_filled(glow, 0.0, accent.gamma_multiply(0.28));
    }
    let shapes: Vec<ClippedShape> = ctx.graphics(|graphics| {
        let Some(list) = graphics.get(layer) else { return Vec::new() };
        list.all_entries().filter(|s| !matches!(s.shape, Shape::Callback(_))).cloned().collect()
    });
    if shapes.is_empty() {
        ctx.data_mut(|d| d.remove::<Arc<Vec<ClippedShape>>>(drop_overlay_id()));
        return;
    }
    let Some(main_origin) = ctx.input(|i| i.viewport().inner_rect.or(i.viewport().outer_rect)).map(|r| r.min).filter(|p| p.is_finite()) else {
        return;
    };
    let to_desktop = TSTransform::from_translation(main_origin.to_vec2());
    let desktop_shapes: Vec<ClippedShape> = shapes
        .into_iter()
        .map(|mut s| {
            s.transform(to_desktop);
            s
        })
        .collect();
    ctx.data_mut(|d| d.insert_temp(drop_overlay_id(), Arc::new(desktop_shapes)));
    ctx.request_repaint();
}

/// Paint any active desktop drop-preview shapes onto a native floating window (`Order::Tooltip`)
/// so an opaque `AlwaysOnTop` palette window on Windows never hides the blue merge indicator.
pub(super) fn paint_in_native_window(ui: &mut Ui) {
    let ctx = ui.ctx();
    if ctx.viewport_id() == ViewportId::ROOT || !any_primary_down(ctx) {
        return;
    }
    let Some(shapes) = ctx.data(|d| d.get_temp::<Arc<Vec<ClippedShape>>>(drop_overlay_id())) else { return };
    let Some(origin) = ctx.input(|i| i.viewport().inner_rect.or(i.viewport().outer_rect)).map(|r| r.min).filter(|p| p.is_finite()) else {
        return;
    };
    let bounds = ui.max_rect();
    let to_local = TSTransform::from_translation(-origin.to_vec2());
    let layer = LayerId::new(Order::Tooltip, drop_overlay_id());
    ctx.move_to_top(layer);
    ctx.graphics_mut(|graphics| {
        let list = graphics.entry(layer);
        for shape in shapes.iter() {
            let mut local = shape.clone();
            local.transform(to_local);
            local.clip_rect = local.clip_rect.intersect(bounds);
            if local.clip_rect.is_positive() {
                let index = list.add(local.clip_rect, Shape::Noop);
                list.mutate_shape(index, |slot| *slot = local);
            }
        }
    });
}

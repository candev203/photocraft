//! Extra OS windows (document windows, Camera Raw, the screen color picker) share the main
//! window's app id, so docks show the PhotoCraft icon on them and Wayland compositors' window
//! rules can match them (Hyprland's `class:`, #6697). Without one their app id is empty.

/// Matches the `.desktop` file and hicolor icon name, so Wayland docks pick up the icon.
pub const APP_ID: &str = "ai.storyteller.photocraft";

/// A builder for an extra OS window, carrying [`APP_ID`].
pub fn builder() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default().with_app_id(APP_ID)
}

/// How long PhotoCraft counts as active after its last window lost the focus: focus moving
/// between its own windows passes through a frame where none has it.
pub const AWAY_DELAY: f64 = 0.25;

/// The level of a dialog's own window (Camera Raw, Layer Style). `active`: one of PhotoCraft's
/// windows has (or just had) the focus; `file_dialog`: a system file dialog is open (Load
/// Settings), which must not open under it.
///
/// These dialogs belong over the main window, as Photoshop's do (owned windows there). egui's
/// windows have no owner, and on Windows and X11 the dock area brings the main window to the
/// front of every normal window whenever PhotoCraft is activated with a modal open
/// (`DockArea::input_blocked`): the taskbar, Alt+Tab, a click on the dimmed window. The dialog
/// then stayed behind it on the same desktop, its keyboard focus kept, so nothing brought it
/// back, and it could only be reached by moving it to another virtual desktop. Above every
/// normal window while PhotoCraft is active, it stays in front of the main window; while another
/// app is active it goes to the bottom (on Windows `Normal` is `HWND_NOTOPMOST`, which would put
/// it in front of the app just activated). macOS raises an app's windows itself and its floating
/// level would cover other apps: there it stays a normal window.
pub fn window_level(active: bool, file_dialog: bool) -> egui::WindowLevel {
    use egui::WindowLevel;
    if cfg!(target_os = "macos") || file_dialog {
        WindowLevel::Normal
    } else if active {
        WindowLevel::AlwaysOnTop
    } else if cfg!(target_os = "windows") {
        WindowLevel::AlwaysOnBottom
    } else {
        WindowLevel::Normal
    }
}

fn monitor_tile(monitor: Option<egui::Vec2>, main: Option<egui::Rect>) -> Option<egui::Rect> {
    let m = monitor.filter(|m| m.is_finite() && m.x >= 1.0 && m.y >= 1.0)?;
    let c = main.map(|r| r.center()).filter(|c| c.is_finite())?;
    Some(egui::Rect::from_min_size(egui::pos2((c.x / m.x).floor() * m.x, (c.y / m.y).floor() * m.y), m))
}

/// Whether the window at `window` (outer rect, desktop points) lies off the monitor the main
/// window is on (`monitor` its size, `main` the main window's outer rect). Only the monitor's
/// size is known: monitors are taken to tile the desktop by it, as `work_area` does. Unknown
/// geometry (Wayland) is not off.
pub fn off_main_monitor(window: Option<egui::Rect>, monitor: Option<egui::Vec2>, main: Option<egui::Rect>) -> bool {
    match (window.filter(|w| w.is_finite()), monitor_tile(monitor, main)) {
        (Some(w), Some(tile)) => !tile.intersects(w),
        _ => false,
    }
}

/// Where a `size` window goes to sit centred over the main window (outer rect `main`), kept on
/// that window's monitor (`monitor` its size). `None` when that isn't known.
pub fn over_main_window(size: egui::Vec2, monitor: Option<egui::Vec2>, main: Option<egui::Rect>) -> Option<egui::Pos2> {
    let tile = monitor_tile(monitor, main)?;
    let at = main?.center() - size / 2.0;
    let max = tile.min + (tile.size() - size).max(egui::Vec2::ZERO);
    Some(egui::pos2(at.x.clamp(tile.min.x, max.x), at.y.clamp(tile.min.y, max.y)))
}

/// Whether the main window gained the keyboard focus this frame.
pub fn main_window_focused(ctx: &egui::Context) -> bool {
    ctx.input_for(egui::ViewportId::ROOT, |i| i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))))
}

/// What keeps a dialog's own window reachable from one frame to the next ([`keep_reachable`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reach {
    /// When one of PhotoCraft's windows last had the keyboard focus (egui time).
    pub last_focused: Option<f64>,
    /// The size of the monitor the window was on last frame: a change means the display it was
    /// on went away (a second monitor unplugged) and the OS moved it.
    pub seen_monitor: Option<egui::Vec2>,
}

/// Run each frame for a dialog shown in its own OS window `window` over the main window. Returns
/// the window's level ([`window_level`]) and, when it was moved back, where to.
///
/// A dialog window left on a second monitor that was then unplugged sat out of sight (Windows
/// moved it under the main window while PhotoCraft wasn't active) while it blocked the main
/// window, so nothing could reopen or close it. It comes back centred over the main window when
/// its monitor goes away, and when `raise` (the user clicked the main window it blocks) finds it
/// minimized or off the main window's monitor; `raise` also brings it to the front. `size` is its
/// size until it has been shown.
pub fn keep_reachable(
    ctx: &egui::Context,
    window: egui::ViewportId,
    reach: &mut Reach,
    size: egui::Vec2,
    file_dialog: bool,
    raise: bool,
) -> (egui::WindowLevel, Option<egui::Pos2>) {
    use egui::ViewportCommand;
    let now = ctx.input(|i| i.time);
    let focused = ctx.input_for(egui::ViewportId::ROOT, |i| i.focused || i.raw.viewports.values().any(|v| v.focused == Some(true)));
    if main_window_focused(ctx) {
        // The main window came to the front (app switcher, a click on it, the Dock) and now
        // covers the dialog on the same screen; a dialog stays in front of its window.
        ctx.send_viewport_cmd_to(window, ViewportCommand::Focus);
    }
    let (monitor, rect, minimized) = ctx.input_for(window, |i| (i.viewport().monitor_size, i.viewport().outer_rect, i.viewport().minimized));
    let (root_monitor, root_rect) = ctx.input_for(egui::ViewportId::ROOT, |i| (i.viewport().monitor_size, i.viewport().outer_rect));
    let gone = reach.seen_monitor.is_some() && monitor != reach.seen_monitor;
    if monitor.is_some() {
        reach.seen_monitor = monitor;
    }
    let lost = raise && (minimized == Some(true) || off_main_monitor(rect, root_monitor, root_rect));
    let mut moved = None;
    if gone || lost {
        moved = over_main_window(rect.map_or(size, |r| r.size()), root_monitor, root_rect);
        if let Some(at) = moved {
            ctx.send_viewport_cmd_to(window, ViewportCommand::OuterPosition(at));
        }
        ctx.send_viewport_cmd_to(window, ViewportCommand::Minimized(false));
    }
    if focused || gone || raise {
        reach.last_focused = Some(now);
    }
    if gone || raise {
        ctx.send_viewport_cmd_to(window, ViewportCommand::WindowLevel(window_level(true, file_dialog)));
        ctx.send_viewport_cmd_to(window, ViewportCommand::Focus);
    }
    let away = reach.last_focused.map_or(f64::INFINITY, |t| now - t);
    if !focused && away < AWAY_DELAY {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((AWAY_DELAY - away).max(0.0)));
    }
    (window_level(away < AWAY_DELAY, file_dialog), moved)
}

#[cfg(test)]
mod tests {
    #[test]
    fn extra_windows_carry_the_app_id() {
        assert_eq!(super::builder().app_id.as_deref(), Some("ai.storyteller.photocraft"));
    }
}

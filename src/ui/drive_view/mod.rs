//! Minimal-Chrome middle file list (breadcrumb + sorted entries) and right inspector pane
//! (file metadata + version history + live inline image preview + live text/code preview).

mod inspector;
mod list;
mod preview;

#[cfg(test)]
mod tests;

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    Frame,
};

use crate::config::DensityMode;

pub use inspector::draw_inspector;
pub use list::{draw_list, register_list_scrollbar};

/// File-list entries that fit in the list pane `area` at `density`: the breadcrumb bar
/// and, when the pane is tall enough, the toolbar sit above the entries.
pub fn list_visible_items(area: Rect, density: DensityMode) -> usize {
    let header_rows = if area.height >= 4 { 2 } else { 1 };
    let list_h = area.height.saturating_sub(header_rows) as usize;
    let row_height: usize = if density == DensityMode::Cozy { 2 } else { 1 };
    (list_h / row_height).max(1)
}

/// Number of header rows rendered at the top of the Inspector pane (title row + action pill bar when tall enough).
pub fn inspector_header_rows(area: Rect) -> u16 {
    if area.height >= 4 {
        2
    } else {
        1
    }
}

/// Scrollable body height of the Inspector pane in terminal rows.
pub fn inspector_body_height(area: Rect) -> usize {
    area.height.saturating_sub(inspector_header_rows(area)) as usize
}

pub(super) fn render_hover_scrollbar(
    frame: &mut Frame,
    geom: bitefoundry_tui_mouse::ScrollbarGeom,
    theme: &crate::ui::theme::Theme,
) {
    let thumb_style = if theme.no_color {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().fg(theme.accent)
    };
    let track_style = theme.muted_style();
    bitefoundry_tui_mouse::render_scrollbar(
        frame.buffer_mut(),
        geom,
        thumb_style,
        track_style,
        bitefoundry_tui_mouse::ScrollbarStyle::TrackAndThumb,
    );
}

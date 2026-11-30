//! Root UI facade: module declarations and re-exports for layout, rendering, and chrome helpers.

pub mod action;
pub mod app;
pub mod chrome;
pub mod drive_view;
pub mod event;
pub mod hitmap;
pub mod keymap;
pub mod markup;
pub mod nav_pane;
pub mod notification;
pub mod overlays;
pub mod pixel_frame;
pub mod render;
pub mod theme;
pub mod toast;

pub use self::chrome::{truncate_width, wrap_lines_to_width, wrapped_line_count};
pub use self::render::{compute_layout, draw, layout_mode, LayoutMode, LayoutPlan};

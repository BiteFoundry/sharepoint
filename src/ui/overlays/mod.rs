//! Overlay stack & HelpOverlay (`?`).

pub mod command_palette;
pub mod confirm;
pub mod context_menu;
pub mod file_picker;
pub mod html_preview;
pub mod image_preview;
pub mod links;
pub mod quick_input;
pub mod search;
pub mod settings;

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::ui::{
    action::Action,
    app::{AppState, UiState},
    hitmap::{ButtonId, HitMap, HitTarget, ScrollId},
    overlays::{
        command_palette::CommandPalette, confirm::ConfirmDialog, context_menu::ContextMenu,
        file_picker::FilePickerOverlay, html_preview::HtmlPreviewOverlay,
        image_preview::ImagePreviewOverlay, links::LinkExtractorOverlay,
        quick_input::QuickInputOverlay, search::SearchOverlay, settings::SettingsState,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    ContextMenu,
    CommandPalette,
    Settings,
    ThemePicker,
    Search,
    FilePicker,
    Links,
    QuickInput,
    ImagePreview,
    HtmlPreview,
    Help,
    Confirm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayOutcome {
    Handled,
    Close,
    Dispatch(Action),
    CloseAndDispatch(Action),
    NotHandled,
}

#[derive(Debug)]
pub enum Overlay {
    ContextMenu(ContextMenu),
    CommandPalette(CommandPalette),
    Settings(SettingsState),
    ThemePicker(Box<bitefoundry_theme::ThemePickerState>),
    Search(SearchOverlay),
    FilePicker(Box<FilePickerOverlay>),
    Links(LinkExtractorOverlay),
    QuickInput(QuickInputOverlay),
    ImagePreview(ImagePreviewOverlay),
    HtmlPreview(Box<HtmlPreviewOverlay>),
    Help(HelpOverlay),
    Confirm(ConfirmDialog),
}

impl Overlay {
    pub fn kind(&self) -> OverlayKind {
        match self {
            Overlay::ContextMenu(_) => OverlayKind::ContextMenu,
            Overlay::CommandPalette(_) => OverlayKind::CommandPalette,
            Overlay::Settings(_) => OverlayKind::Settings,
            Overlay::ThemePicker(_) => OverlayKind::ThemePicker,
            Overlay::Search(_) => OverlayKind::Search,
            Overlay::FilePicker(_) => OverlayKind::FilePicker,
            Overlay::Links(_) => OverlayKind::Links,
            Overlay::QuickInput(_) => OverlayKind::QuickInput,
            Overlay::ImagePreview(_) => OverlayKind::ImagePreview,
            Overlay::HtmlPreview(_) => OverlayKind::HtmlPreview,
            Overlay::Help(_) => OverlayKind::Help,
            Overlay::Confirm(_) => OverlayKind::Confirm,
        }
    }

    pub fn accepts_text(&self) -> bool {
        match self {
            Overlay::Search(_)
            | Overlay::CommandPalette(_)
            | Overlay::FilePicker(_)
            | Overlay::QuickInput(_) => true,
            Overlay::ThemePicker(picker) => picker.filter_active,
            Overlay::HtmlPreview(html) => html.is_editing_input(),
            _ => false,
        }
    }

    pub fn context_menu(menu: ContextMenu) -> Self {
        Overlay::ContextMenu(menu)
    }

    pub fn command_palette() -> Self {
        Overlay::CommandPalette(CommandPalette::new())
    }

    pub fn settings() -> Self {
        Overlay::Settings(SettingsState::default())
    }

    pub fn theme_picker(state: bitefoundry_theme::ThemePickerState) -> Self {
        Overlay::ThemePicker(Box::new(state))
    }

    pub fn search() -> Self {
        Overlay::Search(SearchOverlay::default())
    }

    pub fn file_picker() -> Self {
        Overlay::FilePicker(Box::default())
    }

    pub fn links(overlay: LinkExtractorOverlay) -> Self {
        Overlay::Links(overlay)
    }

    pub fn quick_input(quick: QuickInputOverlay) -> Self {
        Overlay::QuickInput(quick)
    }

    pub fn help() -> Self {
        Overlay::Help(HelpOverlay::default())
    }

    pub fn confirm(message: impl Into<String>, on_confirm: Option<Action>) -> Self {
        Overlay::Confirm(ConfirmDialog::new(message, on_confirm))
    }

    pub fn confirm_spec(
        spec: bitefoundry_tui_chrome::ConfirmSpec,
        on_confirm: Option<Action>,
    ) -> Self {
        Overlay::Confirm(ConfirmDialog::from_spec(spec, on_confirm))
    }

    pub fn confirm_destructive(
        title: impl Into<String>,
        summary: impl Into<String>,
        blast_radius: Vec<(String, String)>,
        on_confirm: Option<Action>,
    ) -> Self {
        Overlay::Confirm(ConfirmDialog::destructive(
            title,
            summary,
            blast_radius,
            on_confirm,
        ))
    }

    pub fn handle(&mut self, action: &Action, app: &AppState, ui: &UiState) -> OverlayOutcome {
        let wheel_step = match action {
            Action::MouseScroll { delta, .. } if *delta < 0 => Some(Action::MoveUp),
            Action::MouseScroll { delta, .. } if *delta > 0 => Some(Action::MoveDown),
            _ => None,
        };
        match self {
            Overlay::ContextMenu(menu) => match wheel_step.as_ref().unwrap_or(action) {
                Action::MoveUp => {
                    menu.prev();
                    OverlayOutcome::Handled
                }
                Action::MoveDown => {
                    menu.next();
                    OverlayOutcome::Handled
                }
                Action::Activate => menu.activate(),
                Action::CloseOverlay => OverlayOutcome::Close,
                Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                _ => OverlayOutcome::Handled,
            },
            Overlay::CommandPalette(palette) => match wheel_step.as_ref().unwrap_or(action) {
                Action::Tab => palette.handle(&Action::MoveDown, app, ui),
                Action::PrevFocus => palette.handle(&Action::MoveUp, app, ui),
                other => palette.handle(other, app, ui),
            },
            Overlay::Settings(settings) => match wheel_step.as_ref().unwrap_or(action) {
                Action::Tab => settings.handle(&Action::MoveDown, app),
                Action::PrevFocus => settings.handle(&Action::MoveUp, app),
                other => settings.handle(other, app),
            },
            Overlay::ThemePicker(picker) => {
                use bitefoundry_theme::ThemePickerOutcome;
                use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
                let map_outcome = |picker: &bitefoundry_theme::ThemePickerState,
                                   outcome: ThemePickerOutcome|
                 -> OverlayOutcome {
                    match outcome {
                        ThemePickerOutcome::None | ThemePickerOutcome::FilterChanged => {
                            OverlayOutcome::Handled
                        }
                        ThemePickerOutcome::PreviewChanged(id) => picker
                            .entry_by_id(&id)
                            .or_else(|| picker.selected_entry())
                            .map_or(OverlayOutcome::Handled, |e| {
                                OverlayOutcome::Dispatch(Action::PreviewTheme(Box::new(
                                    e.tokens.clone(),
                                )))
                            }),
                        ThemePickerOutcome::Confirmed(id) => picker
                            .entry_by_id(&id)
                            .or_else(|| picker.selected_entry())
                            .map_or(OverlayOutcome::Close, |entry| {
                                OverlayOutcome::CloseAndDispatch(Action::ApplyTheme {
                                    id: entry.id.clone(),
                                    label: entry.label.clone(),
                                    tokens: Box::new(entry.tokens.clone()),
                                })
                            }),
                        ThemePickerOutcome::Cancelled { revert_to } => {
                            let original_tokens = picker
                                .entry_by_id(&revert_to)
                                .or_else(|| picker.original_entry())
                                .map(|e| Box::new(e.tokens.clone()));
                            OverlayOutcome::CloseAndDispatch(Action::RevertThemePreview {
                                original_tokens,
                            })
                        }
                    }
                };
                match wheel_step.as_ref().unwrap_or(action) {
                    Action::MoveUp | Action::CursorUp | Action::PrevFocus => {
                        let out = picker.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::MoveDown | Action::CursorDown | Action::Tab => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::ScrollPageUp => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::ScrollPageDown => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::ScrollTop | Action::CursorHome => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::ScrollBottom | Action::CursorEnd => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::OpenSearch if !picker.filter_active => {
                        let out = picker
                            .handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::Input('/') if !picker.filter_active => {
                        let out = picker
                            .handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::Input(ch) if picker.filter_active => {
                        let out = picker
                            .handle_key(KeyEvent::new(KeyCode::Char(*ch), KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::Paste(text) => {
                        let out = picker.handle_paste(text);
                        map_outcome(picker, out)
                    }
                    Action::Backspace if picker.filter_active || !picker.query.is_empty() => {
                        let out = picker
                            .handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::Activate | Action::OverlaySubmit => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::CloseOverlay => {
                        let out =
                            picker.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        map_outcome(picker, out)
                    }
                    Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                    _ => OverlayOutcome::Handled,
                }
            }
            Overlay::Search(search) => search.handle(wheel_step.as_ref().unwrap_or(action), app),
            Overlay::FilePicker(picker) => picker.handle(wheel_step.as_ref().unwrap_or(action)),
            Overlay::Links(links) => links.handle(wheel_step.as_ref().unwrap_or(action)),
            Overlay::QuickInput(input) => input.handle(action),
            Overlay::ImagePreview(preview) => preview.handle(action),
            Overlay::HtmlPreview(html) => html.handle(action, ui),
            Overlay::Help(help) => match action {
                Action::CloseOverlay | Action::Activate | Action::Input('q') => {
                    OverlayOutcome::Close
                }
                Action::MoveUp | Action::CursorUp | Action::Input('k') => {
                    help.scroll_y = help.scroll_y.saturating_sub(1);
                    OverlayOutcome::Handled
                }
                Action::MoveDown | Action::CursorDown | Action::Input('j') => {
                    help.scroll_y = help.scroll_y.saturating_add(1).min(help.max_scroll_y);
                    OverlayOutcome::Handled
                }
                Action::ScrollPageUp => {
                    help.scroll_y = help.scroll_y.saturating_sub(6);
                    OverlayOutcome::Handled
                }
                Action::ScrollPageDown => {
                    help.scroll_y = help.scroll_y.saturating_add(6).min(help.max_scroll_y);
                    OverlayOutcome::Handled
                }
                Action::ScrollTop | Action::CursorHome | Action::Input('g') => {
                    help.scroll_y = 0;
                    OverlayOutcome::Handled
                }
                Action::ScrollBottom | Action::CursorEnd | Action::Input('G') => {
                    help.scroll_y = help.max_scroll_y;
                    OverlayOutcome::Handled
                }
                Action::MouseScroll { delta, .. } => {
                    if *delta < 0 {
                        help.scroll_y = help.scroll_y.saturating_sub((-*delta) as u16);
                    } else {
                        help.scroll_y = help
                            .scroll_y
                            .saturating_add(*delta as u16)
                            .min(help.max_scroll_y);
                    }
                    OverlayOutcome::Handled
                }
                Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                _ => OverlayOutcome::Handled,
            },
            Overlay::Confirm(dialog) => dialog.handle(action),
        }
    }

    pub fn select(&mut self, index: usize) {
        match self {
            Overlay::ContextMenu(menu) => menu.select(index),
            Overlay::CommandPalette(palette) => palette.select(index),
            Overlay::Settings(settings) => settings.select(index),
            Overlay::Search(search) => search.select(index),
            Overlay::FilePicker(picker) => picker.select(index),
            Overlay::Links(links) => links.select(index),
            Overlay::ThemePicker(_)
            | Overlay::QuickInput(_)
            | Overlay::ImagePreview(_)
            | Overlay::HtmlPreview(_)
            | Overlay::Help(_)
            | Overlay::Confirm(_) => {}
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
    ) -> Option<(u16, u16)> {
        match self {
            Overlay::ContextMenu(menu) => {
                menu.draw(frame, area, ui, hitmap);
                None
            }
            Overlay::CommandPalette(palette) => {
                palette.draw(frame, area, app, ui, hitmap);
                None
            }
            Overlay::Settings(settings) => {
                settings.draw(frame, area, app, ui, hitmap);
                None
            }
            Overlay::ThemePicker(picker) => {
                let tokens = ui.theme.to_tokens();
                let layout = bitefoundry_theme::draw_theme_picker_layout(
                    frame,
                    area,
                    picker,
                    &tokens,
                    ui.theme_picker_hover,
                );
                if layout.modal_area.width > 0 && layout.modal_area.height > 0 {
                    hitmap.add(layout.modal_area, HitTarget::OverlayBody);
                }
                ui.theme_picker_layout = layout;
                None
            }
            Overlay::Search(search) => {
                search.draw(frame, area, app, ui, hitmap);
                None
            }
            Overlay::FilePicker(picker) => {
                picker.draw(frame, area, ui, hitmap);
                None
            }
            Overlay::Links(links) => {
                links.draw(frame, area, ui, hitmap);
                None
            }
            Overlay::QuickInput(input) => {
                input.draw(frame, area, ui, hitmap);
                None
            }
            Overlay::ImagePreview(preview) => {
                preview.draw(frame, area, app, ui, hitmap);
                None
            }
            Overlay::HtmlPreview(html) => {
                html.draw(frame, area, app, ui, hitmap);
                None
            }
            Overlay::Help(help) => {
                help.draw(frame, area, ui, hitmap);
                None
            }
            Overlay::Confirm(dialog) => {
                dialog.draw(frame, area, ui, hitmap);
                None
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HelpOverlay {
    pub scroll_y: u16,
    pub max_scroll_y: u16,
}

impl HelpOverlay {
    /// Builds all formatted `?` Help lines from [`crate::ui::action::SHAREPOINT_ACTIONS`].
    pub fn build_help_lines(ui: &UiState) -> Vec<Line<'static>> {
        let groups = crate::ui::action::SHAREPOINT_ACTIONS.help_groups();
        Self::build_group_lines(&groups, &ui.theme)
    }

    fn build_group_lines(
        groups: &[(
            &str,
            Vec<
                &bitefoundry_tui_chrome::ActionDescriptor<
                    crate::ui::action::SharePointActionId,
                    crate::ui::action::SharePointActionScope,
                >,
            >,
        )],
        theme: &crate::ui::theme::Theme,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for (idx, (title, entries)) in groups.iter().enumerate() {
            if idx > 0 {
                lines.push(Line::raw(""));
            }
            lines.push(Line::from(Span::styled(
                format!(" {title}"),
                theme.title(true),
            )));
            for desc in entries {
                if desc.keys.is_empty() {
                    continue;
                }
                let key_str = desc.keys.join(" ");
                let key_col = crate::ui::chrome::truncate_width(&key_str, 18);
                let pad = 20usize.saturating_sub(UnicodeWidthStr::width(key_col.as_str()));
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {key_col}{}", " ".repeat(pad)),
                        theme.accent_style(),
                    ),
                    Span::raw(desc.label.to_string()),
                ]));
            }
        }
        lines
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let theme = &ui.theme;
        let rect = centered_rect(
            area,
            area.width.saturating_sub(4).min(100),
            area.height.saturating_sub(3).min(24),
        );
        bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner = draw_modal_card(
            frame,
            rect,
            "Microsoft SharePoint & OneDrive TUI Help · ↑↓/Wheel Scroll · Esc Close",
            ui,
        );
        draw_overlay_close_pill(frame, rect, ui, hitmap);

        if inner.width == 0 || inner.height == 0 {
            self.max_scroll_y = 0;
            self.scroll_y = 0;
            return;
        }

        let groups = crate::ui::action::SHAREPOINT_ACTIONS.help_groups();
        if inner.width >= 76 {
            let mid = groups.len().div_ceil(2);
            let left_lines = Self::build_group_lines(&groups[..mid.min(groups.len())], theme);
            let right_lines = Self::build_group_lines(&groups[mid.min(groups.len())..], theme);
            let initial_cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(inner);
            let raw_max =
                crate::ui::chrome::wrapped_line_count(&left_lines, initial_cols[0].width).max(
                    crate::ui::chrome::wrapped_line_count(&right_lines, initial_cols[1].width),
                );
            let show_sb = raw_max > inner.height as usize && inner.width > 4;
            let content_area = if show_sb {
                Rect::new(
                    inner.x,
                    inner.y,
                    inner.width.saturating_sub(1),
                    inner.height,
                )
            } else {
                inner
            };
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(content_area);
            let total_rows =
                crate::ui::chrome::wrapped_line_count(&left_lines, columns[0].width).max(
                    crate::ui::chrome::wrapped_line_count(&right_lines, columns[1].width),
                );
            self.max_scroll_y = total_rows
                .saturating_sub(inner.height as usize)
                .min(u16::MAX as usize) as u16;
            self.scroll_y = self.scroll_y.min(self.max_scroll_y);

            frame.render_widget(
                Paragraph::new(left_lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll_y, 0)),
                columns[0],
            );
            frame.render_widget(
                Paragraph::new(right_lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll_y, 0)),
                columns[1],
            );

            if show_sb {
                let sb_area = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
                let mut sb_state =
                    ScrollbarState::new(self.max_scroll_y.saturating_add(1) as usize)
                        .position(self.scroll_y as usize);
                let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .thumb_style(Style::default().fg(theme.accent))
                    .track_style(theme.muted_style());
                frame.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
                let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(
                    sb_area,
                    total_rows,
                    inner.height as usize,
                    self.scroll_y as usize,
                );
                hitmap.add(
                    sb_area,
                    HitTarget::Scrollbar {
                        id: ScrollId::Help,
                        geom,
                    },
                );
            }
        } else {
            let all_lines = Self::build_group_lines(&groups, theme);
            let raw_rows = crate::ui::chrome::wrapped_line_count(&all_lines, inner.width);
            let show_sb = raw_rows > inner.height as usize && inner.width > 2;
            let content_area = if show_sb {
                Rect::new(
                    inner.x,
                    inner.y,
                    inner.width.saturating_sub(1),
                    inner.height,
                )
            } else {
                inner
            };
            let total_rows = crate::ui::chrome::wrapped_line_count(&all_lines, content_area.width);
            self.max_scroll_y = total_rows
                .saturating_sub(inner.height as usize)
                .min(u16::MAX as usize) as u16;
            self.scroll_y = self.scroll_y.min(self.max_scroll_y);

            frame.render_widget(
                Paragraph::new(all_lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll_y, 0)),
                content_area,
            );
            if show_sb {
                let sb_area = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
                let mut sb_state =
                    ScrollbarState::new(self.max_scroll_y.saturating_add(1) as usize)
                        .position(self.scroll_y as usize);
                let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .thumb_style(Style::default().fg(theme.accent))
                    .track_style(theme.muted_style());
                frame.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
                let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(
                    sb_area,
                    total_rows,
                    inner.height as usize,
                    self.scroll_y as usize,
                );
                hitmap.add(
                    sb_area,
                    HitTarget::Scrollbar {
                        id: ScrollId::Help,
                        geom,
                    },
                );
            }
        }
    }
}

/// Renders a borderless tonal elevated modal card (falling back to rounded/ASCII border
/// on non-tonal tiers or `--no-nerd-fonts`).
pub(crate) fn draw_modal_card(frame: &mut Frame, rect: Rect, title: &str, ui: &UiState) -> Rect {
    let mut fs = bitefoundry_tui_chrome::FrameStyles::from_semantic(&ui.theme.styles);
    fs.ascii = ui.icons.is_ascii();
    bitefoundry_tui_chrome::draw_elevated_card(frame.buffer_mut(), rect, title, None, &fs)
}

/// Renders a clickable close pill on the top-right row of a modal when space allows.
pub fn draw_overlay_close_pill(frame: &mut Frame, rect: Rect, ui: &UiState, hitmap: &mut HitMap) {
    let theme = &ui.theme;
    let tonal = theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let close_label = if ui.icons.is_ascii() {
        "[x Esc]"
    } else if tonal {
        " ✕ Esc "
    } else {
        "[✕ Esc]"
    };
    let close_w = close_label.width() as u16;
    if rect.width <= close_w + 6 || rect.height == 0 {
        return;
    }
    let close_x = rect.right().saturating_sub(close_w + 1);
    let close_rect = Rect::new(close_x, rect.y, close_w, 1);
    let style = if tonal {
        theme.surface_pill_label_style(false)
    } else {
        Style::default()
            .fg(theme.fg)
            .bg(theme.elevated_surface_bg())
    };
    frame.render_widget(Paragraph::new(Span::styled(close_label, style)), close_rect);
    hitmap.add_line(
        close_x,
        rect.y,
        close_w,
        HitTarget::Button(ButtonId::OverlayClose),
    );
}

pub fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    bitefoundry_tui_chrome::centered_modal_rect(area, width, height)
}

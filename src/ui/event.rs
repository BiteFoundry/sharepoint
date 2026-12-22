//! Terminal event (key / mouse) -> `Action` conversion.

use std::time::Instant;

use bitefoundry_tui_chrome::{
    is_actionable_key, normalize_ime_key, printable_text_char, WHICH_KEY_TIMEOUT,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};

use crate::ui::{
    action::Action,
    app::{Focus, NarrowPane, UiState},
    hitmap::HitMap,
    keymap::Keymap,
    render::{layout_mode, LayoutMode},
};

/// Leader-aware key event resolver that handles active `which-key` leader states
/// (including expiry, `Esc` cancel, and Korean 2-beolsik IME chord normalization)
/// before falling back to [`key_to_action`].
pub fn resolve_key_with_leader(key: KeyEvent, ui: &mut UiState) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    let now = Instant::now();
    if let Some(leader) = ui.leader {
        if leader.is_expired(now, WHICH_KEY_TIMEOUT)
            || !ui.overlays.is_empty()
            || ui.accepts_text_input()
        {
            ui.leader = None;
        } else {
            let norm = normalize_ime_key(key);
            if norm.code == KeyCode::Esc {
                return Some(Action::CancelLeader);
            }
            if matches!(norm.code, KeyCode::Char('c' | 'C'))
                && norm.modifiers.contains(KeyModifiers::CONTROL)
            {
                ui.leader = None;
                return Some(Action::ForceQuit);
            }
            let has_ctrl_or_alt = norm
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if !has_ctrl_or_alt {
                if let KeyCode::Char(ch) = norm.code {
                    return Some(Action::LeaderChord(ch));
                }
            }
            ui.leader = None;
        }
    }

    let focus = ui.effective_focus();
    if focus != Focus::Overlay
        && layout_mode(ui.term_width) == LayoutMode::Narrow
        && key.modifiers == KeyModifiers::NONE
    {
        let pane = match key.code {
            KeyCode::Char('1') => Some(NarrowPane::Sidebar),
            KeyCode::Char('2') => Some(NarrowPane::Files),
            KeyCode::Char('3') => Some(NarrowPane::Inspector),
            _ => None,
        };
        if let Some(pane) = pane {
            return Some(Action::SelectNarrowPane(pane));
        }
    }
    key_to_action(key, focus, &ui.keymap, ui.accepts_text_input())
}

/// Maps a crossterm `KeyEvent` to an `Action` respecting text input focus,
/// `KeyEventKind::Repeat`, Windows European AltGr symbols, and Korean 2-beolsik IME.
pub fn key_to_action(
    key: KeyEvent,
    focus: Focus,
    keymap: &Keymap,
    text_input: bool,
) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    if text_input {
        if let Some(action) = keymap.resolve_scoped(focus, key) {
            return Some(action);
        }
        if let Some(ch) = printable_text_char(key) {
            return Some(Action::Input(ch));
        }
        let normalized = normalize_ime_key(key);
        return keymap.resolve(focus, normalized);
    }

    let normalized = normalize_ime_key(key);
    if let Some(action) = keymap.resolve(focus, normalized) {
        return Some(action);
    }

    if focus == Focus::Overlay {
        if let Some(ch) = printable_text_char(normalized) {
            return Some(Action::Input(ch));
        }
    }

    None
}

pub fn mouse_to_action(mouse: MouseEvent, _hitmap: &HitMap) -> Option<Action> {
    use ratatui::crossterm::event::{MouseButton, MouseEventKind};

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) if mouse.modifiers.contains(KeyModifiers::ALT) => {
            Some(Action::AltClick {
                column: mouse.column,
                row: mouse.row,
            })
        }
        MouseEventKind::Down(MouseButton::Left) => Some(Action::Click {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Drag(MouseButton::Left) => Some(Action::MouseDrag {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Up(MouseButton::Left) => Some(Action::MouseUp {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Moved => Some(Action::MouseMove {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Down(MouseButton::Right) => Some(Action::OpenContextMenuAt {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::ScrollUp if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(Action::MouseZoom { delta: 1 })
        }
        MouseEventKind::ScrollDown if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(Action::MouseZoom { delta: -1 })
        }
        MouseEventKind::ScrollUp => Some(Action::MouseScroll {
            delta: -3,
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::ScrollDown => Some(Action::MouseScroll {
            delta: 3,
            column: mouse.column,
            row: mouse.row,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEventKind};

    use super::*;
    use crate::ui::overlays::OverlayKind;

    #[test]
    fn key_repeat_is_actionable_and_release_is_ignored() {
        let map = Keymap::default_sharepoint();

        let repeat_j =
            KeyEvent::new_with_kind(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(
            key_to_action(repeat_j, Focus::List, &map, false),
            Some(Action::MoveDown)
        );
        assert_eq!(
            key_to_action(repeat_j, Focus::Overlay, &map, true),
            Some(Action::Input('j'))
        );

        let release_j = KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(key_to_action(release_j, Focus::List, &map, false), None);
        assert_eq!(key_to_action(release_j, Focus::Overlay, &map, true), None);
    }

    #[test]
    fn altgr_symbols_and_korean_ime_respect_text_vs_command_mode() {
        let map = Keymap::default_sharepoint();
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;

        // Windows European AltGr symbols reach text inputs intact.
        for ch in ['@', '€', '{', '}', '[', ']', '\\'] {
            let ev = KeyEvent::new(KeyCode::Char(ch), altgr);
            assert_eq!(
                key_to_action(ev, Focus::Overlay, &map, true),
                Some(Action::Input(ch))
            );
        }

        // Command mode translates 2-beolsik Hangul jamo to physical QWERTY shortcuts.
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅓ'), KeyModifiers::NONE),
                Focus::List,
                &map,
                false,
            ),
            Some(Action::MoveDown)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅇ'), KeyModifiers::NONE),
                Focus::List,
                &map,
                false,
            ),
            Some(Action::DownloadSelected)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅅ'), KeyModifiers::CONTROL),
                Focus::List,
                &map,
                false,
            ),
            Some(Action::OpenOverlay(OverlayKind::ThemePicker))
        );
        // Non-text overlay command keys (e.g. 'q' to close Help / ImagePreview) also normalize.
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅂ'), KeyModifiers::NONE),
                Focus::Overlay,
                &map,
                false,
            ),
            Some(Action::Input('q'))
        );

        // Text input mode NEVER mangles Korean jamo or composed syllables, while still
        // allowing modified global shortcuts (e.g. Ctrl+t via 'ㅅ').
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅂ'), KeyModifiers::NONE),
                Focus::Overlay,
                &map,
                true,
            ),
            Some(Action::Input('ㅂ'))
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('한'), KeyModifiers::NONE),
                Focus::Overlay,
                &map,
                true,
            ),
            Some(Action::Input('한'))
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅅ'), KeyModifiers::CONTROL),
                Focus::Overlay,
                &map,
                true,
            ),
            Some(Action::OpenOverlay(OverlayKind::ThemePicker))
        );
    }
}

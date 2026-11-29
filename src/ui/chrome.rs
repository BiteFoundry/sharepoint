//! Pure UI text truncation, wrapping, and cache-key leaf helpers.
//!
//! Intentionally free of `crate::ui::app` and view/overlay dependencies to keep UI layering acyclic.

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    img_preview::{self, TerminalGraphicsCaps},
    models::DriveItem,
};

pub fn item_revision_key(item: &DriveItem) -> String {
    format!(
        "{}:{}:{}",
        item.effective_drive_id(),
        item.effective_item_id(),
        item.content_revision()
    )
}

pub fn modal_image_cache_key(
    item: &DriveItem,
    cols: u16,
    rows: u16,
    zoom_pct: u16,
    caps: TerminalGraphicsCaps,
) -> String {
    img_preview::preview_image_cache_key(
        "modal",
        &item_revision_key(item),
        cols,
        rows,
        zoom_pct,
        caps.cell_px,
        caps.protocol,
    )
}

pub fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if s.width() <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    let budget = max_w.saturating_sub(1);
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

pub fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let max_w = width as usize;
    if max_w == 0 {
        return lines.len();
    }
    let mut total = 0usize;
    for line in lines {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        if text.is_empty() {
            total += 1;
            continue;
        }
        let mut line_rows = 1usize;
        let mut col = 0usize;
        let mut chars = text.chars().peekable();
        while chars.peek().is_some() {
            let is_ws = chars.peek().is_some_and(|c| c.is_whitespace());
            let mut token = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() != is_ws {
                    break;
                }
                token.push(c);
                chars.next();
            }
            let tok_w = token.width();
            if tok_w == 0 {
                continue;
            }
            if col + tok_w <= max_w {
                col += tok_w;
            } else if is_ws {
                let mut rem = tok_w;
                while col + rem > max_w {
                    let take = max_w.saturating_sub(col);
                    rem = rem.saturating_sub(take);
                    line_rows += 1;
                    col = 0;
                }
                col = rem;
            } else if tok_w <= max_w {
                line_rows += 1;
                col = tok_w;
            } else {
                if col > 0 {
                    line_rows += 1;
                    col = 0;
                }
                for ch in token.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if col + cw > max_w && col > 0 {
                        line_rows += 1;
                        col = cw;
                    } else {
                        col += cw;
                    }
                }
            }
        }
        total += line_rows;
    }
    total
}

/// Pre-wraps styled `Line`s to `width` columns using word-boundary wrapping (`trim: false`),
/// moving lines that already fit without reallocation so callers can slice only visible rows.
pub fn wrap_lines_to_width(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let max_w = width as usize;
    if max_w == 0 {
        return lines;
    }
    let mut out: Vec<Line<'static>> = Vec::with_capacity(lines.len());
    for line in lines {
        if line.width() <= max_w {
            out.push(line);
            continue;
        }
        let line_style = line.style;
        let mut styled_chars: Vec<(char, Style)> = Vec::new();
        for span in line.spans {
            let eff_style = line_style.patch(span.style);
            for ch in span.content.chars() {
                styled_chars.push((ch, eff_style));
            }
        }
        if styled_chars.is_empty() {
            out.push(Line::default());
            continue;
        }
        let push_styled_char = |spans: &mut Vec<Span<'static>>, ch: char, st: Style| {
            if let Some(last) = spans.last_mut() {
                if last.style == st {
                    last.content.to_mut().push(ch);
                    return;
                }
            }
            spans.push(Span::styled(ch.to_string(), st));
        };

        let mut cur_spans: Vec<Span<'static>> = Vec::new();
        let mut col = 0usize;
        let mut idx = 0usize;
        while idx < styled_chars.len() {
            let is_ws = styled_chars[idx].0.is_whitespace();
            let start = idx;
            let mut tok_w = 0usize;
            while idx < styled_chars.len() && styled_chars[idx].0.is_whitespace() == is_ws {
                tok_w += styled_chars[idx].0.width().unwrap_or(0);
                idx += 1;
            }
            let tok = &styled_chars[start..idx];
            if tok_w == 0 {
                for &(ch, st) in tok {
                    push_styled_char(&mut cur_spans, ch, st);
                }
                continue;
            }
            if col + tok_w <= max_w {
                for &(ch, st) in tok {
                    push_styled_char(&mut cur_spans, ch, st);
                }
                col += tok_w;
            } else if is_ws {
                for &(ch, st) in tok {
                    let cw = ch.width().unwrap_or(0);
                    if col + cw > max_w {
                        out.push(Line::from(std::mem::take(&mut cur_spans)));
                        col = 0;
                    }
                    push_styled_char(&mut cur_spans, ch, st);
                    col += cw;
                }
            } else if tok_w <= max_w {
                out.push(Line::from(std::mem::take(&mut cur_spans)));
                for &(ch, st) in tok {
                    push_styled_char(&mut cur_spans, ch, st);
                }
                col = tok_w;
            } else {
                if col > 0 {
                    out.push(Line::from(std::mem::take(&mut cur_spans)));
                    col = 0;
                }
                for &(ch, st) in tok {
                    let cw = ch.width().unwrap_or(0);
                    if col + cw > max_w && col > 0 {
                        out.push(Line::from(std::mem::take(&mut cur_spans)));
                        col = 0;
                    }
                    push_styled_char(&mut cur_spans, ch, st);
                    col += cw;
                }
            }
        }
        out.push(Line::from(cur_spans));
    }
    out
}

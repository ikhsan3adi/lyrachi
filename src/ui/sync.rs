use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
};

use crate::core::text::{display_width, truncate_to_width};
use crate::style::ResolvedStyle;

use super::help::centered_rect;
use super::menu::MIN_AREA_HEIGHT;

const MAX_MODAL_WIDTH: u16 = 96;
const MIN_MODAL_WIDTH: u16 = 56;
const HORIZONTAL_PADDING: u16 = 2;
const CHROME_WIDTH: u16 = 2 + HORIZONTAL_PADDING * 2;
const CHROME_ROWS: u16 = 4;
const MAX_MODAL_HEIGHT: u16 = 18;

pub const MIN_AREA_WIDTH: u16 = MIN_MODAL_WIDTH + 2;
pub const SYNC_MIN_AREA_HEIGHT: u16 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncLine {
    pub text: String,
    pub start_ms: u64,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPickerState {
    pub track_label: String,
    pub lines: Vec<SyncLine>,
    pub selected: usize,
    pub scroll: usize,
}

impl SyncPickerState {
    pub fn new(track_label: String, lines: Vec<SyncLine>, active: Option<usize>) -> Self {
        let selected = lines
            .iter()
            .position(|line| line.is_active)
            .or(active)
            .unwrap_or(0);
        Self {
            track_label,
            lines,
            selected,
            scroll: 0,
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn select_next(&mut self) {
        if self.selected + 1 < self.lines.len() {
            self.selected += 1;
        }
    }

    pub fn selected_line(&self) -> Option<&SyncLine> {
        self.lines.get(self.selected)
    }

    pub fn visible_rows(&self, area_height: u16) -> usize {
        usize::from(area_height)
            .saturating_sub(usize::from(CHROME_ROWS))
            .saturating_sub(1)
            .max(1)
    }

    pub fn clamp_scroll(&mut self, area_height: u16) {
        let rows = self.visible_rows(area_height);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        let max_scroll = self.lines.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
    }
}

pub fn fits_viewport(width: u16, height: u16) -> bool {
    width >= MIN_AREA_WIDTH && height >= SYNC_MIN_AREA_HEIGHT.max(MIN_AREA_HEIGHT)
}

pub fn render(frame: &mut Frame, area: Rect, picker: &SyncPickerState, style: &ResolvedStyle) {
    let mut picker = picker.clone();
    picker.clamp_scroll(area.height);

    let width = modal_width(area.width).min(area.width.saturating_sub(2));
    let content_rows = u16::try_from(picker.lines.len() + 1).unwrap_or(u16::MAX);
    let height = content_rows
        .saturating_add(CHROME_ROWS)
        .min(MAX_MODAL_HEIGHT)
        .min(area.height.saturating_sub(2))
        .max(4);
    let popup = centered_rect(area, width, height);
    frame.render_widget(Clear, popup);

    let inner_width = usize::from(popup.width.saturating_sub(CHROME_WIDTH));
    let rows = picker.visible_rows(popup.height);
    let end = (picker.scroll + rows).min(picker.lines.len());

    let mut lines = Vec::with_capacity(rows + 1);
    lines.push(Line::from(Span::styled(
        truncate_text(&picker.track_label, inner_width),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    for (index, line) in picker
        .lines
        .iter()
        .enumerate()
        .take(end)
        .skip(picker.scroll)
    {
        let text = format!("{:>7}  {}", timestamp(line.start_ms), line.text);
        let row_style = if index == picker.selected {
            selected_style(style)
        } else if line.is_active {
            Style::default().fg(active_fg(style))
        } else {
            Style::default()
        };
        lines.push(full_row_line(&text, inner_width, row_style));
    }

    let border_style = Style::default().fg(accent(style));
    let scrolling = picker.lines.len() > rows;
    let title = if scrolling {
        format!(
            " Tap to sync ({}/{}) ",
            picker.selected + 1,
            picker.lines.len()
        )
    } else {
        " Tap to sync ".to_string()
    };
    let block = Block::default()
        .style(content_style(style))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .padding(Padding::symmetric(HORIZONTAL_PADDING, 1))
        .title(Line::from(Span::styled(
            title,
            Style::default()
                .fg(accent(style))
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(
            Line::from(Span::styled(
                " Up/Down move  Enter sync  Esc cancel ",
                Style::default()
                    .fg(muted_fg(style))
                    .add_modifier(Modifier::DIM),
            ))
            .alignment(Alignment::Right),
        );

    frame.render_widget(
        Paragraph::new(lines)
            .style(content_style(style))
            .block(block),
        popup,
    );
}

fn timestamp(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

fn modal_width(area_width: u16) -> u16 {
    let available = area_width.saturating_sub(2);
    let preferred = area_width.saturating_mul(3) / 4;
    preferred
        .clamp(MIN_MODAL_WIDTH, MAX_MODAL_WIDTH)
        .min(available)
}

fn content_style(style: &ResolvedStyle) -> Style {
    let mut content = Style::default();
    if let Some(surface) = style.surface {
        content = content.bg(surface);
    }
    content
}

fn accent(style: &ResolvedStyle) -> Color {
    style.accent.unwrap_or(Color::Cyan)
}

fn active_fg(style: &ResolvedStyle) -> Color {
    style.active_fg.or(style.accent).unwrap_or(Color::Cyan)
}

fn muted_fg(style: &ResolvedStyle) -> Color {
    style.active_fg.or(style.inactive_fg).unwrap_or(Color::Gray)
}

fn selected_style(style: &ResolvedStyle) -> Style {
    Style::default()
        .fg(accent(style))
        .add_modifier(Modifier::BOLD | Modifier::REVERSED)
}

fn truncate_text(text: &str, width: usize) -> String {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    truncate_to_width(text, width).to_string()
}

fn full_row_line(text: &str, width: usize, style: Style) -> Line<'static> {
    let text = truncate_text(text, width);
    let padding = width.saturating_sub(usize::from(display_width(&text)));
    Line::from(Span::styled(
        format!("{text}{}", " ".repeat(padding)),
        style,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> SyncPickerState {
        SyncPickerState::new(
            "Artist - Title".to_string(),
            (0..4)
                .map(|index| SyncLine {
                    text: format!("line {index}"),
                    start_ms: index * 1_000,
                    is_active: index == 1,
                })
                .collect(),
            None,
        )
    }

    #[test]
    fn preselects_the_active_line() {
        let picker = picker();
        assert_eq!(picker.selected, 1);
        assert_eq!(picker.selected_line().unwrap().text, "line 1");
    }

    #[test]
    fn selection_stops_at_both_ends() {
        let mut picker = picker();
        picker.select_previous();
        picker.select_previous();
        assert_eq!(picker.selected, 0);
        for _ in 0..10 {
            picker.select_next();
        }
        assert_eq!(picker.selected, 3);
    }

    #[test]
    fn scroll_follows_the_selection() {
        let mut picker = SyncPickerState::new(
            "Artist - Title".to_string(),
            (0..40)
                .map(|index| SyncLine {
                    text: format!("line {index}"),
                    start_ms: 0,
                    is_active: false,
                })
                .collect(),
            None,
        );
        for _ in 0..20 {
            picker.select_next();
        }
        picker.clamp_scroll(14);
        assert!(picker.scroll <= picker.selected);
        assert!(picker.selected < picker.scroll + picker.visible_rows(14));

        for _ in 0..40 {
            picker.select_previous();
        }
        picker.clamp_scroll(14);
        assert_eq!(picker.scroll, 0);
    }
}

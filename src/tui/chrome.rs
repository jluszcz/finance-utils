//! What surrounds every screen: the tab bar on the top line, and the footer on
//! the bottom one with the app-wide keys against its right edge.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Tabs, Widget};

/// The least space between the screen's keys and the app-wide ones, so a key
/// cut short never runs into them.
const FOOTER_GAP: u16 = 2;

/// `area` as the tab bar's line, the screen's body, and the footer's line.
pub fn layout(area: Rect) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area)
}

/// The tab bar: one label per screen, `selected` reversed. A label leads with
/// the key that opens its screen.
pub fn render_tabs<'a>(
    frame: &mut Frame,
    area: Rect,
    labels: impl IntoIterator<Item = impl Into<Line<'a>>>,
    selected: usize,
) {
    frame.render_widget(Tabs::new(labels).select(selected).divider("│"), area);
}

/// The footer: `keys` on the left and `app_wide` against the right edge.
///
/// The app-wide keys get exactly their own width, so a terminal too narrow for
/// both cuts off the screen's last keys rather than the way out. An empty
/// `app_wide` leaves the whole line to `keys`.
pub fn render_footer(frame: &mut Frame, area: Rect, keys: impl Widget, app_wide: &str) {
    let app_wide = Line::from(app_wide);
    let gap = if app_wide.width() == 0 { 0 } else { FOOTER_GAP };
    let [left, _, right] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(gap),
        Constraint::Length(u16::try_from(app_wide.width()).unwrap_or(u16::MAX)),
    ])
    .areas(area);
    frame.render_widget(keys, left);
    frame.render_widget(Paragraph::new(app_wide), right);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    fn drawn(width: u16, render: impl FnOnce(&mut Frame)) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal.draw(render).unwrap();
        terminal.backend().buffer().clone()
    }

    fn text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|c| c.symbol()).collect()
    }

    fn footer_at(width: u16, app_wide: &str) -> String {
        text(&drawn(width, |f| {
            render_footer(f, f.area(), Paragraph::new("a add · d delete"), app_wide)
        }))
    }

    #[test]
    fn the_body_is_what_the_tab_bar_and_the_footer_leave() {
        let [tabs, body, footer] = layout(Rect::new(0, 0, 80, 24));
        assert_eq!(tabs, Rect::new(0, 0, 80, 1));
        assert_eq!(body, Rect::new(0, 1, 80, 22));
        assert_eq!(footer, Rect::new(0, 23, 80, 1));
    }

    #[test]
    fn the_tab_bar_reverses_only_the_selected_screen() {
        let buffer = drawn(20, |f| render_tabs(f, f.area(), ["1 One", "2 Two"], 1));
        assert_eq!(text(&buffer).trim_end(), " 1 One │ 2 Two");
        assert!(!buffer[(1, 0)].modifier.contains(Modifier::REVERSED));
        assert!(buffer[(9, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_tab_label_can_be_built_when_it_is_drawn() {
        let count = 3;
        let buffer = drawn(20, |f| {
            render_tabs(f, f.area(), [format!("1 One ({count})")], 0)
        });
        assert_eq!(text(&buffer).trim_end(), " 1 One (3)");
    }

    #[test]
    fn the_app_wide_keys_sit_against_the_right_edge() {
        assert_eq!(footer_at(30, "q quit"), "a add · d delete        q quit");
    }

    #[test]
    fn a_narrow_footer_cuts_the_screens_keys_and_keeps_the_app_wide_ones() {
        assert_eq!(footer_at(18, "q quit"), "a add · d   q quit");
    }

    #[test]
    fn app_wide_keys_in_double_width_characters_are_not_cut_off() {
        let drawn = footer_at(30, "年 quit");
        assert!(drawn.ends_with("quit"), "{drawn}");
    }

    #[test]
    fn with_no_app_wide_keys_the_screens_keys_have_the_whole_line() {
        assert_eq!(footer_at(16, ""), "a add · d delete");
    }
}

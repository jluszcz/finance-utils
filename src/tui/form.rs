//! The keys a form's fields answer alike, whichever application's form they
//! are in. What a form's fields are, how focus moves between them and how
//! they are drawn stay with the application.

use super::date::{self, Step};
use super::text::{Edit, TextBuffer, edit_key, is_bare};
use chrono::NaiveDate;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// What a key left a form to do.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Stay open.
    Continue,
    /// Save, and close if the save succeeds.
    Submit,
    /// Close without saving.
    Cancel,
}

/// Answer a key in a text field: `←`/`→` move the caret, and [`edit_key`]
/// reads the rest. A caret motion is [`Edit::Moved`] even at an end of the
/// line, where there is nowhere to go.
pub fn text_key(text: &mut TextBuffer, key: KeyEvent) -> Edit {
    match key.code {
        KeyCode::Left if is_bare(key) => text.step(-1),
        KeyCode::Right if is_bare(key) => text.step(1),
        _ => return edit_key(text, key),
    }
    Edit::Moved
}

/// Answer a key in a date field: the keys [`Step::from_key`] reads step the
/// date, and [`edit_key`] reads the rest.
///
/// A step key is the field's own even when [`date::stepped`] has no date to
/// step, so a `[` is never typed into a half-written date.
pub fn date_key(text: &mut TextBuffer, key: KeyEvent, today: NaiveDate) -> Edit {
    let Some(step) = Step::from_key(key) else {
        return edit_key(text, key);
    };
    match date::stepped(text.value(), today, step) {
        Some(next) => {
            text.set(next);
            Edit::Changed
        }
        None => Edit::Moved,
    }
}

/// Write a date field out as `YYYY-MM-DD`, for when focus leaves it or the
/// form is submitted. Text that is not a date stays as typed, to be fixed.
pub fn normalize_date(text: &mut TextBuffer, today: NaiveDate) {
    if let Some(date) = date::normalized(text.value(), today) {
        text.set(date);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn with(modifiers: KeyModifiers, code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, 20).unwrap()
    }

    /// What `raw` reads after `key` in a date field, and what the key did.
    fn dated(raw: &str, key: KeyEvent) -> (String, Edit) {
        let mut text = TextBuffer::from(raw);
        let edit = date_key(&mut text, key, today());
        (text.value().to_string(), edit)
    }

    #[test]
    fn arrows_move_the_caret_in_a_text_field_and_typing_lands_there() {
        let mut text = TextBuffer::from("ab");
        assert_eq!(text_key(&mut text, key(KeyCode::Left)), Edit::Moved);
        assert_eq!(text_key(&mut text, key(KeyCode::Char('x'))), Edit::Changed);
        assert_eq!(text.value(), "axb");
        assert_eq!(text_key(&mut text, key(KeyCode::Right)), Edit::Moved);
        assert_eq!(text.caret(), 3);
    }

    #[test]
    fn a_modified_arrow_leaves_a_text_field_alone() {
        let mut text = TextBuffer::from("ab");
        let ctrl_left = with(KeyModifiers::CONTROL, KeyCode::Left);
        assert_eq!(text_key(&mut text, ctrl_left), Edit::Ignored);
        assert_eq!(text.caret(), 2);
    }

    #[test]
    fn brackets_are_typed_into_a_text_field() {
        let mut text = TextBuffer::default();
        text_key(&mut text, key(KeyCode::Char('[')));
        assert_eq!(text.value(), "[");
    }

    #[test]
    fn arrows_step_a_date_a_day_shift_a_week_and_brackets_a_month() {
        for (pressed, want) in [
            (key(KeyCode::Right), "2026-02-01"),
            (key(KeyCode::Left), "2026-01-30"),
            (with(KeyModifiers::SHIFT, KeyCode::Right), "2026-02-07"),
            (with(KeyModifiers::SHIFT, KeyCode::Left), "2026-01-24"),
            (key(KeyCode::Char(']')), "2026-02-28"),
            (key(KeyCode::Char('[')), "2025-12-31"),
        ] {
            let got = dated("2026-01-31", pressed);
            assert_eq!(got, (want.to_string(), Edit::Changed), "{pressed:?}");
        }
    }

    #[test]
    fn a_step_key_is_not_typed_into_a_date_it_cannot_step() {
        for raw in ["", "2/30"] {
            let got = dated(raw, key(KeyCode::Char(']')));
            assert_eq!(got, (raw.to_string(), Edit::Moved));
        }
    }

    #[test]
    fn any_other_key_edits_the_text_of_a_date() {
        let got = dated("2/1", key(KeyCode::Char('3')));
        assert_eq!(got, ("2/13".to_string(), Edit::Changed));
        let ctrl_right = with(KeyModifiers::CONTROL, KeyCode::Right);
        assert_eq!(dated("2/1", ctrl_right), ("2/1".to_string(), Edit::Ignored));
    }

    #[test]
    fn a_date_is_written_out_in_full_and_text_that_is_not_one_is_kept() {
        for (raw, want) in [("2/13", "2026-02-13"), ("2/30", "2/30"), ("", "")] {
            let mut text = TextBuffer::from(raw);
            normalize_date(&mut text, today());
            assert_eq!(text.value(), want);
        }
    }

    #[test]
    fn text_that_is_not_a_date_keeps_its_caret() {
        let mut text = TextBuffer::from("soon");
        text.start();
        normalize_date(&mut text, today());
        assert_eq!(text.caret(), 0);
    }
}

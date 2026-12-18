//! Dates as a person types and reads them.

use super::text::is_bare;
use anyhow::{Context, Result, anyhow};
use chrono::{Datelike, Months, NaiveDate, TimeDelta};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// `M/D`, `M/D/YY` or `M/D/YYYY` -- a US-style month and day, with the year
/// optional.
///
/// Without a year, the date is the one nearest `today`: `11/30` typed in
/// December is the November just gone, and `1/2` the January coming. A day
/// equally far either way takes the later one. Two digits of year
/// are this century, since nothing typed into these fields predates it.
///
/// The month and day are one or two digits each, so a year written first
/// (`2026/01/16`) is refused rather than guessed at.
pub fn parse_shorthand(raw: &str, today: NaiveDate) -> Result<NaiveDate> {
    let raw = raw.trim();
    let malformed = || anyhow!("not a M/D, M/D/YY or M/D/YYYY date: {raw:?}");
    let number = |part: &str, digits: &[usize]| -> Result<u32> {
        let part = part.trim();
        if !digits.contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(malformed());
        }
        part.parse().map_err(|_| malformed())
    };
    let parts: Vec<&str> = raw.split('/').collect();
    let (month, day, year) = match parts[..] {
        [month, day] => (month, day, None),
        [month, day, year] => (month, day, Some(year)),
        _ => return Err(malformed()),
    };
    let month = number(month, &[1, 2])?;
    let day = number(day, &[1, 2])?;
    let no_such_date = || anyhow!("no such date: {raw:?}");
    match year {
        Some(year) => {
            let year = number(year, &[2, 4])?;
            let year = if year < 100 { 2000 + year } else { year };
            let year = i32::try_from(year).map_err(|_| malformed())?;
            NaiveDate::from_ymd_opt(year, month, day).ok_or_else(no_such_date)
        }
        None => [1, 0, -1]
            .into_iter()
            .filter_map(|offset| NaiveDate::from_ymd_opt(today.year() + offset, month, day))
            // `min_by_key` keeps the first of equals, and the years are
            // tried latest first, so a tie goes forward.
            .min_by_key(|date| (*date - today).num_days().abs())
            .ok_or_else(no_such_date),
    }
}

/// The date as `YYYY-MM-DD`.
pub fn iso(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// `YYYY-MM-DD`, or the US-style dates [`parse_shorthand`] reads. A slash
/// means the US order, so `2026/01/16` is refused rather than guessed at.
pub fn parse(raw: &str, today: NaiveDate) -> Result<NaiveDate> {
    let raw = raw.trim();
    if raw.contains('/') {
        return parse_shorthand(raw, today);
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .with_context(|| format!("not a YYYY-MM-DD or M/D[/YY] date: {raw:?}"))
}

/// `raw` written out as `YYYY-MM-DD` when it is a date: what a field shows
/// once focus leaves it. `None` for text that is not a date, which stays as
/// typed.
pub fn normalized(raw: &str, today: NaiveDate) -> Option<String> {
    parse(raw, today).ok().map(iso)
}

/// The date `raw` means, written out, when `raw` does not already say it in
/// full: what a form with nowhere for focus to go shows beside the field.
pub fn resolved(raw: &str, today: NaiveDate) -> Option<String> {
    normalized(raw, today).filter(|text| text != raw.trim())
}

/// `raw` stepped by `step`, written out. `None` when `raw` is not a date
/// (blank, or half typed) or the step runs off the calendar: the keys nudge a
/// date already there rather than conjure one.
pub fn stepped(raw: &str, today: NaiveDate, step: Step) -> Option<String> {
    step.apply(parse(raw, today).ok()?).map(iso)
}

/// [`parse`], where blank is an answer rather than a refusal: an undated
/// row, a rule that does not end.
pub fn parse_opt(raw: &str, today: NaiveDate) -> Result<Option<NaiveDate>> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    parse(raw, today).map(Some)
}

/// How far one keypress moves a date: a day, a week with `Shift`, or a month
/// on `[`/`]`.
///
/// One value rather than a direction and a magnitude, so a form's answer to
/// the keys is one match on its focus. A selector that has no week or month
/// to move reads [`Step::direction`] and ignores the size, so a modified
/// arrow is never a dead key on it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Step {
    amount: i64,
    unit: Unit,
}

/// A month is not a number of days, so the unit travels with the amount
/// rather than being flattened into days before the month it lands in is
/// known.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Unit {
    Days,
    Months,
}

impl Step {
    /// `→`.
    pub const NEXT: Step = Step::days(1);
    /// `←`.
    pub const PREVIOUS: Step = Step::days(-1);
    /// `Shift`+`→`.
    pub const NEXT_WEEK: Step = Step::days(7);
    /// `Shift`+`←`.
    pub const PREVIOUS_WEEK: Step = Step::days(-7);
    /// `]`.
    pub const NEXT_MONTH: Step = Step::months(1);
    /// `[`.
    pub const PREVIOUS_MONTH: Step = Step::months(-1);

    /// A step of `amount` days, negative for backwards: for a step the six
    /// constants do not cover, such as a fortnight's prefill.
    pub const fn days(amount: i64) -> Step {
        Step {
            amount,
            unit: Unit::Days,
        }
    }

    /// A step of `amount` calendar months, negative for backwards, clamping
    /// the day as [`Step::apply`] does.
    pub const fn months(amount: i64) -> Step {
        Step {
            amount,
            unit: Unit::Months,
        }
    }

    /// The date `from` steps to, or `None` where the calendar runs out. A
    /// month step clamps the day into the month it lands on, as chrono does:
    /// the 31st has nowhere else to go in a thirty-day month.
    pub fn apply(self, from: NaiveDate) -> Option<NaiveDate> {
        match self.unit {
            Unit::Days => from.checked_add_signed(TimeDelta::days(self.amount)),
            Unit::Months => {
                let months = Months::new(u32::try_from(self.amount.unsigned_abs()).ok()?);
                match self.amount {
                    ..0 => from.checked_sub_months(months),
                    _ => from.checked_add_months(months),
                }
            }
        }
    }

    /// Which way, which is all a selector takes.
    pub fn direction(self) -> isize {
        self.amount.signum() as isize
    }

    /// The step a date field's key means, or `None` for any other key.
    /// Read through [`is_bare`]: `Ctrl` means text editing everywhere, and a
    /// modifier nothing binds must not fall through to the bare key.
    pub fn from_key(key: KeyEvent) -> Option<Step> {
        if !is_bare(key) {
            return None;
        }
        let week = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Right if week => Some(Step::NEXT_WEEK),
            KeyCode::Left if week => Some(Step::PREVIOUS_WEEK),
            KeyCode::Right => Some(Step::NEXT),
            KeyCode::Left => Some(Step::PREVIOUS),
            KeyCode::Char(']') => Some(Step::NEXT_MONTH),
            KeyCode::Char('[') => Some(Step::PREVIOUS_MONTH),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn today() -> NaiveDate {
        day(2026, 1, 20)
    }

    #[test]
    fn m_d_shorthand_takes_the_year_nearest_today() {
        assert_eq!(parse_shorthand("1/30", today()).unwrap(), day(2026, 1, 30));
        assert_eq!(parse_shorthand("1/2", today()).unwrap(), day(2026, 1, 2));
        assert_eq!(parse_shorthand("3/1", today()).unwrap(), day(2026, 3, 1));
        assert_eq!(
            parse_shorthand("12/28", today()).unwrap(),
            day(2025, 12, 28)
        );
    }

    #[test]
    fn m_d_typed_in_late_december_for_january_is_next_year() {
        assert_eq!(
            parse_shorthand("1/2", day(2026, 12, 30)).unwrap(),
            day(2027, 1, 2)
        );
    }

    #[test]
    fn m_d_typed_in_december_for_last_month_is_this_year() {
        assert_eq!(
            parse_shorthand("11/30", day(2026, 12, 18)).unwrap(),
            day(2026, 11, 30)
        );
    }

    /// A tie needs the year between the candidates to hold a February 29th:
    /// across 365 days the two distances always differ by one.
    #[test]
    fn m_d_exactly_half_a_year_either_way_goes_forward() {
        // 2027-03-01 and 2028-03-01 are each 183 days from 2027-08-31.
        assert_eq!(
            parse_shorthand("3/1", day(2027, 8, 31)).unwrap(),
            day(2028, 3, 1)
        );
    }

    #[test]
    fn february_29th_without_a_year_takes_the_nearest_leap_year() {
        assert_eq!(
            parse_shorthand("2/29", day(2027, 12, 1)).unwrap(),
            day(2028, 2, 29)
        );
        assert!(parse_shorthand("2/29", day(2026, 1, 20)).is_err());
    }

    #[test]
    fn a_two_or_four_digit_year_is_taken_as_written() {
        assert_eq!(parse_shorthand("4/7/26", today()).unwrap(), day(2026, 4, 7));
        assert_eq!(
            parse_shorthand("4/7/2019", today()).unwrap(),
            day(2019, 4, 7)
        );
        assert_eq!(
            parse_shorthand("12/31/99", today()).unwrap(),
            day(2099, 12, 31)
        );
    }

    #[test]
    fn a_year_of_any_other_length_is_refused() {
        for bad in ["4/7/2", "4/7/202", "4/7/20266", "4/7/", "4/7/26/1"] {
            assert!(parse_shorthand(bad, today()).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn shorthand_is_trimmed_and_needs_a_slash() {
        assert_eq!(
            parse_shorthand(" 1/30 ", today()).unwrap(),
            day(2026, 1, 30)
        );
        for bad in ["130", ""] {
            assert!(parse_shorthand(bad, today()).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn text_that_is_not_a_date_is_refused() {
        for bad in ["13/1", "2/30", "2/30/26", "2026/01/16", "+1/2", "1/-2"] {
            assert!(parse_shorthand(bad, today()).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn a_date_is_written_year_first() {
        assert_eq!(iso(day(2026, 1, 6)), "2026-01-06");
    }

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn a_full_date_or_m_d_shorthand_parses() {
        assert_eq!(parse("2026-03-04", today()).unwrap(), day(2026, 3, 4));
        assert_eq!(parse(" 3/4 ", today()).unwrap(), day(2026, 3, 4));
        assert_eq!(parse("3/4/27", today()).unwrap(), day(2027, 3, 4));
    }

    #[test]
    fn a_year_first_date_written_with_slashes_is_refused() {
        assert!(parse("2026/01/16", today()).is_err());
    }

    #[test]
    fn a_full_date_that_does_not_exist_is_refused() {
        let err = parse("2026-02-30", today()).unwrap_err();
        assert!(format!("{err:#}").contains("2026-02-30"), "{err:#}");
    }

    #[test]
    fn a_day_and_a_week_step_either_way() {
        assert_eq!(Step::NEXT.apply(day(2026, 1, 31)), Some(day(2026, 2, 1)));
        assert_eq!(
            Step::PREVIOUS.apply(day(2026, 1, 1)),
            Some(day(2025, 12, 31))
        );
        assert_eq!(
            Step::NEXT_WEEK.apply(day(2026, 1, 28)),
            Some(day(2026, 2, 4))
        );
        assert_eq!(
            Step::PREVIOUS_WEEK.apply(day(2026, 1, 4)),
            Some(day(2025, 12, 28))
        );
    }

    #[test]
    fn a_month_step_clamps_the_day_into_a_shorter_month() {
        assert_eq!(
            Step::NEXT_MONTH.apply(day(2026, 1, 31)),
            Some(day(2026, 2, 28))
        );
        assert_eq!(
            Step::NEXT_MONTH.apply(day(2028, 1, 31)),
            Some(day(2028, 2, 29))
        );
        assert_eq!(
            Step::PREVIOUS_MONTH.apply(day(2026, 3, 31)),
            Some(day(2026, 2, 28))
        );
    }

    #[test]
    fn a_step_reports_only_its_direction() {
        assert_eq!(Step::NEXT_MONTH.direction(), 1);
        assert_eq!(Step::PREVIOUS_WEEK.direction(), -1);
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn arrows_step_a_day_shift_arrows_a_week_and_brackets_a_month() {
        let none = KeyModifiers::NONE;
        assert_eq!(
            Step::from_key(press(KeyCode::Right, none)),
            Some(Step::NEXT)
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Left, none)),
            Some(Step::PREVIOUS)
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Right, KeyModifiers::SHIFT)),
            Some(Step::NEXT_WEEK)
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Left, KeyModifiers::SHIFT)),
            Some(Step::PREVIOUS_WEEK)
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Char(']'), none)),
            Some(Step::NEXT_MONTH)
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Char('['), none)),
            Some(Step::PREVIOUS_MONTH)
        );
    }

    #[test]
    fn a_key_with_ctrl_held_or_one_nothing_binds_is_no_step() {
        assert_eq!(
            Step::from_key(press(KeyCode::Right, KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            Step::from_key(press(KeyCode::Char('x'), KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn a_step_past_the_end_of_the_calendar_is_none() {
        assert_eq!(Step::NEXT.apply(NaiveDate::MAX), None);
        assert_eq!(Step::PREVIOUS_MONTH.apply(NaiveDate::MIN), None);
    }

    fn june_first() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 6, 1).unwrap()
    }

    #[test]
    fn stepping_text_that_holds_a_date_writes_out_the_stepped_date() {
        assert_eq!(
            stepped("2026-01-31", june_first(), Step::NEXT).as_deref(),
            Some("2026-02-01")
        );
        assert_eq!(
            stepped("7/4", june_first(), Step::NEXT_WEEK).as_deref(),
            Some("2026-07-11")
        );
    }

    #[test]
    fn stepping_blank_or_half_typed_text_leaves_it_alone() {
        assert_eq!(stepped("", june_first(), Step::NEXT), None);
        assert_eq!(stepped("2026-0", june_first(), Step::NEXT), None);
        assert_eq!(stepped("7/", june_first(), Step::NEXT), None);
    }

    #[test]
    fn normalizing_writes_out_any_date_and_leaves_other_text_alone() {
        assert_eq!(
            normalized("7/4", june_first()).as_deref(),
            Some("2026-07-04")
        );
        assert_eq!(
            normalized(" 2026-07-04 ", june_first()).as_deref(),
            Some("2026-07-04")
        );
        assert_eq!(normalized("7/", june_first()), None);
    }

    #[test]
    fn a_shorthand_resolves_to_the_date_it_means_but_a_full_date_resolves_to_nothing() {
        assert_eq!(resolved("7/4", june_first()).as_deref(), Some("2026-07-04"));
        assert_eq!(resolved(" 2026-07-04 ", june_first()), None);
        assert_eq!(resolved("nonsense", june_first()), None);
    }

    #[test]
    fn a_blank_optional_date_is_none_and_anything_else_must_parse() {
        assert_eq!(parse_opt("  ", june_first()).unwrap(), None);
        assert_eq!(
            parse_opt("7/4", june_first()).unwrap(),
            NaiveDate::from_ymd_opt(2026, 7, 4)
        );
        assert!(parse_opt("7/", june_first()).is_err());
    }
}

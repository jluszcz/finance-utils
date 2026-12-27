//! The colors a signed figure takes on screen. Which figures take one is each
//! application's to say.
//!
//! `Color::Rgb` rather than the ANSI names, which are whatever the terminal's
//! theme makes them. Mid-tone, so they read on a light ground and a dark one.

use ratatui::style::Color;

/// A figure on the wrong side of zero.
pub const NEGATIVE: Color = Color::Rgb(178, 34, 34);

/// A figure that is good news.
pub const POSITIVE: Color = Color::Rgb(70, 170, 70);

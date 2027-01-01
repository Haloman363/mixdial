//! Mixdial: game / chat balance on Linux. Built for the SteelSeries Arctis Nova 7 dial, works without it.
//!
//! Two programs share this: `mixdial` (src/main.rs) has the window, and `mixdial-background` only turns the dial into
//! volumes. They are apart so the one that always runs carries no interface toolkit.
pub mod dial;
pub mod instance;
pub mod paint;
pub mod popup;
pub mod pulse;
pub mod settings;

pub const APP_ID: &str = "io.github.haloman363.Mixdial";

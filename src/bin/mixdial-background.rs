//! The dial and its popup, without a window.
use std::sync::Mutex;

use mixdial::{dial, instance, settings::Settings};

fn main() {
    instance::leave_appimage();
    let Some(_lock) = instance::claim(false) else { return }; // already running
    dial::watch(&Mutex::new(Settings::load()), |_| {});
}

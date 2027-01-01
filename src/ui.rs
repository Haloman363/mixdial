//! The window.
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, fs, io, thread};

use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel,
};

use mixdial::dial::{self, Event, State};
use mixdial::paint::{Canvas, Mix};
use mixdial::pulse::Pulse;
use mixdial::settings::{self, LABELS, Settings, parse_color};
use mixdial::{APP_ID, instance};

slint::include_modules!();

const UDEV_FIX: &str = "echo 'KERNEL==\"hidraw*\", ATTRS{idVendor}==\"1038\", ATTRS{idProduct}==\"22a1\", \
TAG+=\"uaccess\"' | sudo tee /etc/udev/rules.d/70-mixdial.rules && sudo udevadm control --reload && \
sudo udevadm trigger";

thread_local! {
    /// For events from other threads.
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

struct App {
    window: MainWindow,
    /// Shared with the dial's thread.
    settings: Arc<Mutex<Settings>>,
    /// None in the demo.
    pulse: Option<RefCell<Pulse>>,
    values: Cell<[u32; 2]>,
    muted: Cell<[bool; 2]>,
    /// Name and description, in the order the dropdowns show them.
    outputs: RefCell<Vec<(String, String)>>,
    quit: Cell<bool>,
    refresh_timer: Timer,
    toast_timer: Timer,
}

/// (game, chat) percentages for a balance of -100 (all game) to 100 (all chat).
fn split_balance(balance: i32) -> [u32; 2] {
    [100 - balance.clamp(0, 100) as u32, (100 + balance.clamp(-100, 0)) as u32]
}

fn dial_picture(mix: &Mix, pixels: u32) -> Image {
    let mut canvas = Canvas::new(252.0, 252.0, pixels.max(1) as f32 / 252.0);
    canvas.dial((126.0, 126.0), 117.0, 18.0, mix);
    Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &canvas.pixels,
        canvas.width,
        canvas.height,
    ))
}

impl App {
    fn mix(&self) -> Mix {
        let colors = self.settings.lock().unwrap().colors;
        Mix { values: self.values.get(), muted: self.muted.get(), colors }
    }

    fn target(&self, side: usize) -> String {
        self.settings.lock().unwrap().targets[side].clone()
    }

    fn change(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings.lock().unwrap();
        change(&mut settings);
        if self.pulse.is_some() {
            let saved = settings.save();
            drop(settings);
            self.check(saved, "");
        }
    }

    /// Tell how it went. Says nothing about a success without a message.
    fn check(&self, result: io::Result<()>, success: &str) {
        match result {
            Ok(()) if success.is_empty() => {}
            Ok(()) => self.toast(success),
            Err(e) => self.toast(&format!("Could not save: {e}")),
        }
    }

    fn toast(&self, text: &str) {
        self.window.set_toast(text.into());
        let window = self.window.as_weak();
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(4), move || {
            window.unwrap().set_toast("".into());
        });
    }

    fn set_levels(&self, values: [u32; 2]) {
        self.values.set(values);
        if let Some(pulse) = &self.pulse {
            let targets = self.settings.lock().unwrap().targets.clone();
            for (target, value) in targets.iter().zip(values) {
                pulse.borrow_mut().set_volume(target, value);
            }
        }
        self.sync();
    }

    fn set_mute(&self, output: &str, on: bool) {
        if let Some(pulse) = &self.pulse {
            pulse.borrow_mut().set_mute(output, on);
        }
    }

    /// Ask the server for the outputs and their levels.
    fn refresh(&self) {
        let targets = self.settings.lock().unwrap().targets.clone();
        let mut outputs: Vec<(String, String)> = match &self.pulse {
            None => [("game_output", "Game"), ("chat_output", "Chat"), ("music_output", "Music")]
                .map(|(name, description)| (name.into(), description.into()))
                .into(),
            Some(pulse) => {
                let sinks = pulse.borrow_mut().sinks();
                let (mut values, mut muted) = (self.values.get(), [false; 2]);
                for (side, target) in targets.iter().enumerate() {
                    if let Some(sink) = sinks.iter().find(|s| s.name == *target) {
                        values[side] = sink.volume.min(100);
                        muted[side] = sink.muted;
                    }
                }
                self.values.set(values);
                self.muted.set(muted);
                sinks.into_iter().map(|s| (s.name, s.description)).collect()
            }
        };
        for target in targets {
            // keep a saved output selectable while it is unplugged
            if !outputs.iter().any(|(name, _)| *name == target) {
                let description = format!("{target} (not connected)");
                outputs.push((target, description));
            }
        }
        if *self.outputs.borrow() != outputs {
            let names: Vec<SharedString> = outputs.iter().map(|(_, description)| description.into()).collect();
            *self.outputs.borrow_mut() = outputs;
            self.window.set_outputs(ModelRc::new(VecModel::from(names)));
            self.window.set_channels(ModelRc::default()); // the dropdowns start over with the new list
        }
        self.sync();
    }

    /// Show what we know.
    fn sync(&self) {
        let (w, mix) = (&self.window, self.mix());
        let channels = [0, 1].map(|side| {
            let target = self.target(side);
            let output = self.outputs.borrow().iter().position(|(name, _)| *name == target);
            Channel {
                label: LABELS[side].into(),
                value: mix.values[side] as i32,
                muted: mix.muted[side],
                color: Color::from_argb_encoded(0xff000000 | mix.colors[side]),
                output: output.map_or(-1, |i| i as i32),
            }
        });
        // change rows in place: a new list would end a drag
        let model = w.get_channels();
        use slint::Model;
        if model.row_count() == channels.len() {
            for (i, channel) in channels.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&channel) {
                    model.set_row_data(i, channel);
                }
            }
        } else {
            w.set_channels(ModelRc::new(VecModel::from(Vec::from(channels))));
        }
        w.set_balance(mix.values[1] as i32 - mix.values[0] as i32);
        w.set_headline(mix.label().into());
        w.set_revision(w.get_revision().wrapping_add(1));
    }

    fn on_event(&self, event: Event) {
        let w = &self.window;
        match event {
            Event::Dial(values) => {
                self.values.set(values);
                self.sync();
            }
            // once it is quiet, so a slider that is being dragged does not jump back
            Event::Outputs => self.refresh_timer.start(TimerMode::SingleShot, Duration::from_millis(150), || {
                with_app(|app| app.refresh());
            }),
            Event::State(state, name) => {
                let text = match state {
                    State::Connected => "●  USB connected",
                    State::Searching => "○  No dial found  ·  software controls",
                    State::Denied => "!  No permission to read the dial",
                };
                let name = if name.is_empty() { name } else { format!("  ·  {name}") };
                w.set_status(format!("{text}{name}").into());
                w.set_connected(state == State::Connected);
                w.set_denied(state == State::Denied);
            }
        }
    }

    fn pick_output(&self, side: usize, index: usize) {
        let Some((new, _)) = self.outputs.borrow().get(index).cloned() else { return };
        let old = self.target(side);
        if new == old {
            return;
        }
        if self.muted.get()[side] {
            self.set_mute(&old, false); // do not leave an output muted that no button shows
        }
        self.change(|s| {
            let other = 1 - side;
            if s.targets[other] == new {
                s.targets[other] = old; // two sliders on one output would fight, so swap
            }
            s.targets[side] = new;
        });
        self.refresh();
    }

    fn show_settings(&self) {
        let s = self.settings.lock().unwrap();
        self.window.set_popup(s.popup);
        self.window.set_background_on(s.background);
        self.window.set_autostart(settings::autostart());
    }

    fn export(&self, path: PathBuf) {
        let mut json = self.settings.lock().unwrap().to_json();
        json["autostart"] = settings::autostart().into();
        match fs::write(path, format!("{json:#}")) {
            Ok(()) => self.toast("Settings exported"),
            Err(e) => self.toast(&format!("Export failed: {e}")),
        }
    }

    fn import(&self, path: PathBuf) {
        let raw = fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).map_err(|e| e.to_string()));
        let raw = match raw {
            Ok(raw) if ["popup", "colors", "targets"].iter().any(|key| raw.get(key).is_some()) => raw,
            Ok(_) => return self.toast("Import failed: not a Mixdial settings file"),
            Err(e) => return self.toast(&format!("Import failed: {e}")),
        };
        self.toast("Settings imported");
        self.change(|s| *s = Settings { setup_done: true, ..Settings::from_json(&raw) });
        if let (Some(on), Some(_)) = (raw["autostart"].as_bool(), &self.pulse) {
            self.check(settings::set_autostart(on), "");
        }
        self.show_settings();
        self.refresh();
    }
}

fn with_app(run: impl FnOnce(&Rc<App>)) {
    let app = APP.with_borrow(Clone::clone);
    if let Some(app) = app {
        run(&app);
    }
}

/// Ask for a file with the desktop's own dialog, then run `then` with it.
fn choose_file(save: bool, then: fn(&App, PathBuf)) {
    thread::spawn(move || {
        let file = env::home_dir().unwrap_or_default().join("mixdial-settings.json");
        let mut kdialog = Command::new("kdialog");
        kdialog.arg(if save { "--getsavefilename" } else { "--getopenfilename" }).arg(&file);
        let mut zenity = Command::new("zenity");
        zenity.arg("--file-selection").arg("--filename").arg(&file);
        if save {
            zenity.args(["--save", "--confirm-overwrite"]);
        }
        let mut dialogs = [zenity, kdialog];
        if env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("KDE")) {
            dialogs.reverse();
        }
        let output = dialogs.iter_mut().find_map(|dialog| dialog.stderr(Stdio::null()).output().ok());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(|app| match output {
                None => app.toast("Install zenity or kdialog to choose a file"),
                Some(output) if output.status.success() => {
                    let path = String::from_utf8_lossy(&output.stdout);
                    then(app, path.trim_end_matches('\n').into());
                }
                Some(_) => {} // cancelled
            });
        });
    });
}

fn connect(app: &Rc<App>) {
    let w = &app.window;
    // the callbacks live in the window, which lives in the app, which lives as long as the process
    macro_rules! on {
        ($name:ident, |$app:ident $(, $arg:ident)*| $run:expr) => {{
            let $app = app.clone();
            w.$name(move |$($arg),*| $run);
        }};
    }
    on!(on_paint_dial, |app, pixels, _revision| dial_picture(&app.mix(), pixels as u32));
    on!(on_balance_changed, |app, balance| app.set_levels(split_balance(balance)));
    on!(on_level_changed, |app, side, value| {
        let mut values = app.values.get();
        values[side as usize] = value as u32;
        app.values.set(values);
        if let Some(pulse) = &app.pulse {
            pulse.borrow_mut().set_volume(&app.target(side as usize), value as u32);
        }
        app.sync();
    });
    on!(on_mute_toggled, |app, side| {
        let (side, mut muted) = (side as usize, app.muted.get());
        muted[side] = !muted[side];
        app.muted.set(muted);
        app.set_mute(&app.target(side), muted[side]);
        app.sync();
    });
    on!(on_output_picked, |app, side, index| app.pick_output(side as usize, index as usize));
    on!(on_edit_color, |app, side| app.window.set_editing(side));
    on!(on_color_picked, |app, side, text| {
        let color = parse_color(text.trim());
        if let Some(color) = color {
            app.change(|s| s.colors[side as usize] = color);
            app.sync();
        }
        color.is_some()
    });
    on!(on_popup_toggled, |app, on| {
        app.change(|s| s.popup = on);
        app.show_settings();
    });
    on!(on_background_toggled, |app, on| {
        app.change(|s| s.background = on);
        app.show_settings();
    });
    on!(on_autostart_toggled, |app, on| {
        if app.pulse.is_some() {
            app.check(settings::set_autostart(on), "");
        }
        app.show_settings();
    });
    on!(on_welcomed, |app| app.change(|s| s.setup_done = true));
    on!(on_copied, |app| app.toast("Copied. Paste it into a terminal."));
    on!(on_install, |app| app.check(settings::add_to_menu(), "Added to your application menu"));
    on!(on_quit, |app| {
        app.quit.set(true);
        let _ = slint::quit_event_loop();
    });
    w.on_export(|| choose_file(true, App::export));
    w.on_import(|| choose_file(false, App::import));
    w.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        CloseRequestResponse::HideWindow
    });
}

fn save_picture(window: &MainWindow, path: &str) -> Result<(), String> {
    let picture = window.window().take_snapshot().map_err(|e| e.to_string())?;
    let file = fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(io::BufWriter::new(file), picture.width(), picture.height());
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(picture.as_bytes()).map_err(|e| e.to_string())
}

/// Returns whether Mixdial should carry on in the background.
pub fn run(demo: bool, shot: Option<String>) -> Result<bool, String> {
    let (_lock, listener) = match demo {
        true => (None, None),
        // the background process hands over to the window
        false => (instance::claim(true), instance::listen_for_show()),
    };
    let window = MainWindow::new().map_err(|e| e.to_string())?;
    let _ = slint::set_xdg_app_id(APP_ID);
    let app = Rc::new(App {
        window,
        settings: Arc::new(Mutex::new(Settings::load())),
        pulse: (!demo).then(|| RefCell::new(Pulse::new(false))),
        values: Cell::new(if demo { [100, 62] } else { [100; 2] }),
        muted: Cell::default(),
        outputs: RefCell::default(),
        quit: Cell::default(),
        refresh_timer: Timer::default(),
        toast_timer: Timer::default(),
    });
    APP.set(Some(app.clone()));
    connect(&app);

    let w = &app.window;
    w.set_version(env!("CARGO_PKG_VERSION").into());
    w.set_fix_command(UDEV_FIX.into());
    w.set_app_icon(dial_picture(&Mix { values: [100, 62], muted: [false; 2], colors: settings::COLORS }, 64));
    app.show_settings();
    app.refresh();
    if demo {
        app.on_event(Event::State(State::Connected, "Arctis Nova 7".into()));
    } else {
        app.on_event(Event::State(State::Searching, String::new()));
        if !app.settings.lock().unwrap().setup_done {
            w.set_page(Page::Welcome);
        }
        let settings = app.settings.clone();
        thread::spawn(move || {
            dial::watch(&settings, |event| {
                let _ = slint::invoke_from_event_loop(move || with_app(|app| app.on_event(event)));
            })
        });
        if settings::autostart() {
            let _ = settings::set_autostart(true); // the AppImage may have moved since the last launch
        }
    }
    if let Some(listener) = listener {
        thread::spawn(move || {
            for _ in listener.incoming() {
                // a window that opens again comes to the front; on Wayland nothing else does that
                let _ = slint::invoke_from_event_loop(|| {
                    with_app(|app| {
                        let _ = app.window.hide();
                        let _ = app.window.show();
                    })
                });
            }
        });
    }
    w.show().map_err(|e| e.to_string())?;
    if let Some(path) = shot {
        Timer::single_shot(Duration::from_secs(1), move || {
            with_app(|app| {
                if let Err(e) = save_picture(&app.window, &path) {
                    eprintln!("mixdial: {e}");
                }
                app.quit.set(true);
            });
            let _ = slint::quit_event_loop();
        });
    }
    slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
    let stay = !demo && !app.quit.get() && app.settings.lock().unwrap().background;
    Ok(stay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance() {
        assert_eq!(split_balance(0), [100, 100]);
        assert_eq!(split_balance(-60), [100, 40]);
        assert_eq!(split_balance(100), [0, 100]);
    }
}

//! The headset's dial, the Game and Chat outputs, and the loop that connects them.
//!
//! Protocol (USB interface 5, confirmed on 1038:22A1): each report is [0x45, game 0-100, chat 0-100, padding].
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

use crate::paint::Mix;
use crate::popup::Popup;
use crate::pulse::{Module, Pulse};
use crate::settings::{CHANNELS, LABELS, Settings};

const DEVICE: &str = "1038:22A1";
const HEADSET: &str = "Arctis_Nova_7";

const SETTLE: Duration = Duration::from_millis(200);
/// Changes wake us, this is a safety net.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Searching,
    Denied,
    Connected,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// The dial came or went, with its name.
    State(State, String),
    Dial([u32; 2]),
    /// Outputs or volumes changed on the server.
    Outputs,
}

/// Game and chat percentages from a HID report, or None if it is something else.
fn parse_report(data: &[u8]) -> Option<[u32; 2]> {
    match *data {
        [0x45, game @ 0..=100, chat @ 0..=100, ..] => Some([game.into(), chat.into()]),
        _ => None,
    }
}

fn find_hidraw(base: &Path) -> Option<PathBuf> {
    fs::read_dir(base).ok()?.flatten().find_map(|entry| {
        let target = fs::canonicalize(entry.path().join("device")).ok()?;
        let interface = target.parent()?.file_name()?.to_str()?;
        (target.to_str()?.to_uppercase().contains(DEVICE) && interface.ends_with(":1.5"))
            .then(|| Path::new("/dev").join(entry.file_name()))
    })
}

/// "Arctis Nova 7" for /dev/hidrawN, or nothing if the kernel does not say.
fn device_name(base: &Path, device: &Path) -> String {
    let uevent = base.join(device.file_name().unwrap_or_default()).join("device/uevent");
    let text = fs::read_to_string(uevent).unwrap_or_default();
    let name = text.lines().find_map(|line| line.strip_prefix("HID_NAME=")).unwrap_or_default();
    name.strip_prefix("SteelSeries ").unwrap_or(name).trim().into()
}

/// Where Game and Chat should be heard: the Arctis if present, else the default output.
fn pick_output<'a>(sinks: &'a [String], default: &str) -> Option<&'a str> {
    let headset = sinks.iter().find(|s| s.contains(HEADSET));
    // a channel looped into itself would feed back
    let default = sinks.iter().find(|s| *s == default && !CHANNELS.contains(&s.as_str()));
    let real = sinks.iter().find(|s| s.starts_with("alsa_output") || s.starts_with("bluez_output"));
    headset.or(default).or(real).map(String::as_str)
}

#[derive(Debug, PartialEq)]
enum Step {
    Load(&'static str, String),
    Unload(u32),
}

/// What to do so both channels exist and reach the output. Outputs somebody else set up are left alone.
fn plan_modules(sinks: &[String], modules: &[Module], output: Option<&str>) -> Vec<Step> {
    let has = |module: &Module, word: &str| module.argument.split_whitespace().any(|w| w == word);
    let mut plan = Vec::new();
    for (sink, label) in CHANNELS.iter().zip(LABELS) {
        let mut ours = modules.iter().any(|m| has(m, &format!("sink_name={sink}")));
        if !sinks.iter().any(|s| s == sink) {
            let arguments = format!("sink_name={sink} sink_properties=device.description={label}");
            plan.push(Step::Load("module-null-sink", arguments));
            ours = true;
        }
        let Some(output) = output.filter(|_| ours) else { continue };
        let source = format!("source={sink}.monitor");
        let loops = || modules.iter().filter(|m| m.name == "module-loopback" && has(m, &source));
        if loops().any(|m| has(m, &format!("sink={output}"))) {
            continue;
        }
        plan.extend(loops().map(|m| Step::Unload(m.index))); // it points at the old output
        let options = "latency_msec=20 sink_dont_move=true source_dont_move=true";
        plan.push(Step::Load("module-loopback", format!("{source} sink={output} {options}")));
    }
    plan
}

/// Create or re-route the channels. True if anything changed.
pub fn ensure_channels(pulse: &mut Pulse) -> bool {
    pulse.forget_channels();
    let Some(default) = pulse.default_sink() else { return false }; // no audio server right now
    let sinks: Vec<String> = pulse.sinks().into_iter().map(|s| s.name).collect();
    let Some(modules) = pulse.modules() else { return false };
    let plan = plan_modules(&sinks, &modules, pick_output(&sinks, &default));
    for step in &plan {
        match step {
            Step::Load(name, arguments) => pulse.load_module(name, arguments),
            Step::Unload(index) => pulse.unload_module(*index),
        }
    }
    if !plan.is_empty() {
        // WirePlumber restores a new output's old volume within 10 ms, over anything set before that
        sleep(Duration::from_millis(50));
    }
    !plan.is_empty()
}

/// The newest complete report that is waiting. Err if the device is gone.
fn read_dial(mut device: impl Read) -> Result<Option<[u32; 2]>, ()> {
    let (mut mix, mut data) = (None, [0; 64]);
    loop {
        match device.read(&mut data) {
            Ok(0) => return Err(()),
            Ok(n) => mix = parse_report(&data[..n]).or(mix),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(mix),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(()),
        }
    }
}

/// Wakes when a hidraw device appears or gets other permissions.
struct DeviceWatch(Option<OwnedFd>);

impl DeviceWatch {
    fn new() -> Self {
        DeviceWatch(
            inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)
                .ok()
                .filter(|fd| inotify::add_watch(fd, "/dev", WatchFlags::CREATE | WatchFlags::ATTRIB).is_ok()),
        )
    }

    /// Whether it was about a hidraw device.
    fn take(&self) -> bool {
        let Some(fd) = &self.0 else { return false };
        let mut buffer = [std::mem::MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(fd, &mut buffer);
        let mut ours = false;
        while let Ok(event) = events.next() {
            ours |= event.file_name().is_some_and(|name| name.to_bytes().starts_with(b"hidraw"));
        }
        ours
    }
}

/// Runs forever: keeps the channels alive, sets the volumes when the dial turns and shows the popup.
pub fn watch(settings: &Mutex<Settings>, report: impl Fn(Event)) -> ! {
    let base = Path::new("/sys/class/hidraw");
    // for trying things without a headset: a pipe that carries reports
    let fake = std::env::var_os("MIXDIAL_DEVICE").map(PathBuf::from);
    let (mut pulse, mut popup, devices) = (Pulse::new(true), Popup::default(), DeviceWatch::new());
    let mut device: Option<File> = None;
    let mut last = None;
    let now = Instant::now();
    let (mut look_at, mut ensure_at, mut ensured) = (now, now, None::<Instant>);

    loop {
        if device.is_none() && Instant::now() >= look_at {
            look_at = Instant::now() + LOOK_AGAIN;
            let path = fake.clone().or_else(|| find_hidraw(base));
            let opened = path.as_ref().map(|path| {
                OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path)
            });
            match opened {
                Some(Ok(file)) => {
                    device = Some(file);
                    last = None;
                    report(Event::State(State::Connected, device_name(base, &path.unwrap())));
                }
                Some(Err(e)) if e.kind() == ErrorKind::PermissionDenied => {
                    report(Event::State(State::Denied, String::new()));
                }
                _ => report(Event::State(State::Searching, String::new())),
            }
        }

        let now = Instant::now();
        let changes = pulse.take_changes();
        if changes.outputs {
            // let a burst settle, and look at most once a second
            let earliest = ensured.map_or(now, |at| at + Duration::from_secs(1));
            ensure_at = ensure_at.min(earliest.max(now + SETTLE));
        }
        if now >= ensure_at {
            ensured = Some(now);
            ensure_channels(&mut pulse);
            // without a server, try again soon
            ensure_at = now + if pulse.fd().is_some() { LOOK_AGAIN } else { Duration::from_secs(2) };
            report(Event::Outputs);
        } else if changes.levels {
            report(Event::Outputs);
        }

        let mut wait = ensure_at.saturating_duration_since(Instant::now());
        if device.is_none() {
            wait = wait.min(look_at.saturating_duration_since(Instant::now()));
        }
        if let Some(left) = popup.tick() {
            wait = wait.min(left);
        }
        if pulse.has_changes() {
            wait = Duration::ZERO;
        }
        // round up, so we never wake just before it is time
        let wait = Timespec::try_from(wait + Duration::from_millis(1)).unwrap_or_default();
        let (mut dial_ready, mut devices_ready) = (false, false);
        {
            let mut fds = Vec::with_capacity(3);
            fds.extend(device.as_ref().map(|d| PollFd::new(d, PollFlags::IN)));
            fds.extend(devices.0.as_ref().map(|d| PollFd::new(d, PollFlags::IN)));
            let server = pulse.fd();
            fds.extend(server.as_ref().map(|s| PollFd::new(s, PollFlags::IN)));
            if poll(&mut fds, Some(&wait)).is_ok() {
                let ready: Vec<bool> = fds.iter().map(|f| !f.revents().is_empty()).collect();
                let first = device.is_some() as usize;
                dial_ready = device.is_some() && ready[0];
                devices_ready = devices.0.is_some() && ready[first];
            }
        }
        if devices_ready && devices.take() {
            look_at = look_at.min(Instant::now() + SETTLE); // udev sets the permissions a moment later
        }
        if !dial_ready {
            continue;
        }
        match read_dial(device.as_ref().unwrap()) {
            Ok(Some(mix)) if last != Some(mix) => {
                last = Some(mix);
                let s = settings.lock().unwrap().clone();
                for (target, percent) in s.targets.iter().zip(mix) {
                    pulse.set_volume(target, percent);
                }
                report(Event::Dial(mix));
                if s.popup {
                    let muted = s.targets.each_ref().map(|t| pulse.sink(t).is_some_and(|sink| sink.muted));
                    popup.show(&Mix { values: mix, muted, colors: s.colors });
                }
            }
            Ok(_) => {}
            Err(()) => {
                device = None;
                look_at = Instant::now() + Duration::from_secs(2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn module(index: u32, name: &str, argument: &str) -> Module {
        Module { index, name: name.into(), argument: argument.into() }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mixdial-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reports() {
        assert_eq!(parse_report(&[0x45, 100, 40, 0]), Some([100, 40]));
        for bad in [&[0x44, 100, 40][..], &[0x45, 200, 40], &[0x45], &[]] {
            assert_eq!(parse_report(bad), None);
        }
    }

    #[test]
    fn newest_report_wins() {
        struct Reports(Vec<Vec<u8>>);
        impl Read for Reports {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let next = self.0.pop().ok_or(ErrorKind::WouldBlock)?;
                out[..next.len()].copy_from_slice(&next);
                Ok(next.len())
            }
        }
        let waiting = vec![vec![0x10, 1, 2], vec![0x45, 100, 60], vec![0x45, 100, 90]]; // popped from the end
        assert_eq!(read_dial(Reports(waiting)), Ok(Some([100, 60])));
        assert_eq!(read_dial(Reports(vec![])), Ok(None));
        assert_eq!(read_dial(&[][..]), Err(()));
    }

    #[test]
    fn finds_and_names_the_dial() {
        let dir = temp("hidraw");
        for (name, interface) in [("hidraw0", 3), ("hidraw1", 5)] {
            let device = dir.join(format!("usb/1-1:1.{interface}/0003:1038:22A1.0001"));
            fs::create_dir_all(&device).unwrap();
            fs::write(device.join("uevent"), "HID_ID=1\nHID_NAME=SteelSeries Arctis Nova 7\n").unwrap();
            fs::create_dir_all(dir.join("class").join(name)).unwrap();
            std::os::unix::fs::symlink(&device, dir.join("class").join(name).join("device")).unwrap();
        }
        let class = dir.join("class");
        assert_eq!(find_hidraw(&class), Some("/dev/hidraw1".into()));
        assert_eq!(device_name(&class, Path::new("/dev/hidraw1")), "Arctis Nova 7");
        assert_eq!(device_name(&class, Path::new("/dev/hidraw9")), "");
        assert_eq!(find_hidraw(&dir.join("none")), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn output_without_a_headset() {
        let sinks = names(&["game_output", "alsa_output.speakers", "x.Arctis_Nova_7"]);
        assert_eq!(pick_output(&sinks, "alsa_output.speakers"), Some("x.Arctis_Nova_7"));
        assert_eq!(pick_output(&sinks[..2], "game_output"), Some("alsa_output.speakers"));
        assert_eq!(pick_output(&sinks[..1], "game_output"), None);
    }

    #[test]
    fn creates_missing_channels_and_leaves_others_alone() {
        let plan = plan_modules(&[], &[], Some("headset"));
        let loaded: Vec<_> = plan.iter().map(|s| if let Step::Load(name, _) = s { *name } else { "" }).collect();
        assert_eq!(loaded, ["module-null-sink", "module-loopback", "module-null-sink", "module-loopback"]);
        assert_eq!(plan_modules(&names(&CHANNELS), &[], Some("headset")), []);
    }

    #[test]
    fn moves_the_loopback_when_the_output_changes() {
        let ours = module(1, "module-null-sink", "sink_name=game_output x");
        let sinks = names(&CHANNELS);
        let plan = plan_modules(&sinks, &[ours], Some("headset"));
        assert!(matches!(&plan[..], [Step::Load("module-loopback", a)] if a.contains("source=game_output.monitor")));

        let modules = [
            module(1, "module-null-sink", "sink_name=game_output x"),
            module(2, "module-loopback", "source=game_output.monitor sink=speakers x"),
        ];
        assert_eq!(plan_modules(&sinks, &modules, Some("speakers")), []);
        let plan = plan_modules(&sinks, &modules, Some("headset"));
        assert_eq!(plan[0], Step::Unload(2));
        assert!(matches!(&plan[1], Step::Load(_, a) if a.contains("sink=headset ")));
    }

    /// Changes the outputs of the running audio server, so only on request.
    #[test]
    fn audio_server() {
        if std::env::var_os("MIXDIAL_TEST_SERVER").is_none() {
            return;
        }
        fn settles(mut ok: impl FnMut() -> bool) {
            assert!((0..200).any(|_| ok() || {
                sleep(Duration::from_millis(10));
                false
            }));
        }
        let (mut pulse, mut watcher) = (Pulse::new(false), Pulse::new(true));
        assert!(ensure_channels(&mut pulse));
        assert!(!ensure_channels(&mut pulse));
        assert!(watcher.default_sink().is_some());
        sleep(Duration::from_millis(200));
        watcher.take_changes();
        assert_eq!(pulse.sink("game_output").unwrap().description, "Game");
        for percent in [0, 29, 70, 100] {
            pulse.set_volume("game_output", percent);
            settles(|| pulse.sink("game_output").unwrap().volume == percent);
        }
        for on in [true, false] {
            pulse.set_mute("game_output", on);
            settles(|| pulse.sink("game_output").unwrap().muted == on);
        }
        settles(|| watcher.take_changes().levels);
        pulse.set_volume("no_such_output", 50); // ignored
        assert_eq!(pulse.sink("no_such_output"), None);
        let ours: Vec<u32> = pulse
            .modules()
            .unwrap()
            .iter()
            .filter(|m| CHANNELS.iter().any(|c| m.argument.contains(c)))
            .map(|m| m.index)
            .collect();
        assert_eq!(ours.len(), 4);
        ours.into_iter().for_each(|index| pulse.unload_module(index));
        settles(|| watcher.take_changes().outputs);
        settles(|| pulse.sink("game_output").is_none());
    }
}

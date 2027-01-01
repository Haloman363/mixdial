//! Runs the real program in the background.
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};
use std::{env, fs, process};

/// Only one Mixdial runs per user, so only one test at a time.
static ONE: Mutex<()> = Mutex::new(());

struct Running(Child, PathBuf);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = fs::remove_dir_all(&self.1);
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("mixdial-{name}-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn mixdial(dir: &PathBuf) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mixdial"));
    command.arg("--background").env("XDG_DATA_HOME", dir).env("XDG_CONFIG_HOME", dir).env_remove("APPIMAGE");
    command
}

fn wait_until(mut ok: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if ok() {
            return true;
        }
        sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn lets_go_of_the_appimage() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = folder("appimage");
    fs::create_dir_all(dir.join("mixdial")).unwrap();
    fs::write(dir.join("mixdial/mixdial.py"), "the copy that 0.4 left").unwrap();
    // the AppImage runtime passes a pipe like this and waits until everybody closed it
    let (mut held, keepalive) = std::io::pipe().unwrap();
    rustix::io::fcntl_setfd(&keepalive, rustix::io::FdFlags::empty()).unwrap();
    let child = mixdial(&dir).env("APPIMAGE", "/x.AppImage").env("PULSE_SERVER", "unix:/nonexistent").spawn().unwrap();
    let mut running = Running(child, dir.clone());
    drop(keepalive);
    rustix::io::ioctl_fionbio(&held, true).unwrap();
    assert!(wait_until(|| matches!(held.read(&mut [0]), Ok(0))), "the pipe is still open");

    let copy = dir.join("mixdial/mixdial-background");
    assert!(running.0.try_wait().unwrap().is_none(), "it stopped");
    assert_eq!(fs::read_link(format!("/proc/{}/exe", running.0.id())).unwrap(), copy.canonicalize().unwrap());
    assert!(!dir.join("mixdial/mixdial.py").exists());

    // a second one sees the first and leaves
    assert!(mixdial(&dir).status().unwrap().success());
    assert!(running.0.try_wait().unwrap().is_none());
    assert!(held.as_raw_fd() > 0);
}

/// Changes the outputs of the running audio server, so only on request.
#[test]
fn the_dial_sets_the_volumes() {
    if env::var_os("MIXDIAL_TEST_SERVER").is_none() {
        return;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = folder("dial");
    let device = dir.join("hidraw0");
    assert!(Command::new("mkfifo").arg(&device).status().unwrap().success());
    let mut dial = fs::OpenOptions::new().read(true).write(true).open(&device).unwrap();
    let child = mixdial(&dir).env("MIXDIAL_DEVICE", &device).env_remove("DISPLAY").spawn().unwrap();
    let _running = Running(child, dir.clone());

    let volume = |sink: &str| {
        let output = Command::new("pactl").args(["get-sink-volume", sink]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.split_whitespace().find_map(|word| word.strip_suffix('%')?.parse::<u32>().ok())
    };
    assert!(wait_until(|| volume("game_output").is_some() && volume("chat_output").is_some()), "no outputs");
    sleep(Duration::from_millis(300));
    for (game, chat) in [(100, 40), (35, 100), (100, 100)] {
        dial.write_all(&[0x45, game, chat, 0]).unwrap();
        let expected = (Some(game as u32), Some(chat as u32));
        assert!(wait_until(|| (volume("game_output"), volume("chat_output")) == expected), "{game} {chat}");
    }
}

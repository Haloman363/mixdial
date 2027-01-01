//! One Mixdial per user, and moving between the window, the background process and the AppImage.
use std::io;
use std::os::fd::BorrowedFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;
use std::{env, fs};

use rustix::io::FdFlags;
use rustix::process::{Signal, getuid, kill_process};

use crate::{APP_ID, settings};

const BACKGROUND: &str = "mixdial-background";

/// Abstract: there is no file, and the kernel frees the name when we die.
fn address(name: &str) -> io::Result<SocketAddr> {
    SocketAddr::from_abstract_name(format!("{name}.{}", getuid().as_raw()))
}

/// Hold this user's Mixdial name until exit. None if another Mixdial has it, unless `take_over` stops that one.
pub fn claim(take_over: bool) -> Option<UnixListener> {
    claim_name(APP_ID, take_over)
}

fn claim_name(name: &str, take_over: bool) -> Option<UnixListener> {
    let address = address(name).ok()?;
    for _ in 0..200 {
        match UnixListener::bind_addr(&address) {
            Ok(lock) => return Some(lock),
            Err(_) if !take_over => return None,
            Err(_) => {}
        }
        // an error means it is starting or already gone
        if let Ok(peer) = UnixStream::connect_addr(&address)
            && let Ok(owner) = rustix::net::sockopt::socket_peercred(&peer)
        {
            let _ = kill_process(owner.pid, Signal::TERM);
        }
        sleep(Duration::from_millis(10));
    }
    None
}

fn window_name() -> String {
    format!("{APP_ID}.window")
}

/// Where other Mixdials ask for our window.
pub fn listen_for_show() -> Option<UnixListener> {
    UnixListener::bind_addr(&address(&window_name()).ok()?).ok()
}

/// Ask a Mixdial that has a window to show it. False if there is none.
pub fn show_running() -> bool {
    address(&window_name()).and_then(|address| UnixStream::connect_addr(&address)).is_ok()
}

/// Become the background process, which is a program next to this one. Only returns if that fails.
pub fn exec_background() -> io::Error {
    match env::current_exe() {
        Ok(program) => Command::new(program.with_file_name(BACKGROUND)).exec(),
        Err(e) => e,
    }
}

/// For the background process: carry on from a copy of this program, because a running AppImage cannot be updated ("Text file busy").
pub fn leave_appimage() {
    if env::var_os("APPIMAGE").is_none() {
        return;
    }
    let folder = settings::data_dir().join("mixdial");
    let copy = folder.join(BACKGROUND);
    let Ok(program) = env::current_exe() else { return };
    // a replaced copy still counts as the copy, so it cannot start itself in circles
    if program.parent() == fs::canonicalize(&folder).ok().as_deref() {
        return;
    }
    let tmp = folder.join(format!("{BACKGROUND}.{}", std::process::id()));
    let copied = fs::create_dir_all(&folder)
        .and_then(|_| fs::copy(&program, &tmp)) // keeps it executable
        .and_then(|_| fs::rename(&tmp, &copy));
    if copied.is_err() {
        let _ = fs::remove_file(tmp);
        return; // still works from inside the AppImage
    }
    let _ = fs::remove_file(folder.join("mixdial.py")); // from 0.4
    // the AppImage stays mounted while anyone holds the pipe it passed us
    for entry in fs::read_dir("/proc/self/fd").into_iter().flatten().flatten() {
        if let Some(fd) = entry.file_name().to_str().and_then(|n| n.parse().ok()).filter(|&fd: &i32| fd > 2) {
            // SAFETY: only used for this call; a number that is closed by now gives an error
            let _ = rustix::io::fcntl_setfd(unsafe { BorrowedFd::borrow_raw(fd) }, FdFlags::CLOEXEC);
        }
    }
    let _ = env::set_current_dir("/"); // the same goes for a folder inside it
    let _ = Command::new(copy).exec();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_runs() {
        let name = format!("mixdial-test-{}", std::process::id());
        let first = claim_name(&name, false).unwrap();
        assert!(claim_name(&name, false).is_none());
        drop(first);
        assert!(claim_name(&name, true).is_some());
    }
}

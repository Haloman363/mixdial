//! The window, and the command line.
mod ui;

use std::process::ExitCode;

use mixdial::instance;

const HELP: &str = "Mixdial: balance game audio against voice chat

  mixdial                 open the window
  mixdial --background    only the dial and its popup, without a window
  mixdial --demo          try it without a headset, never touches audio
  mixdial --shot out.png  save a picture of the window and quit
  mixdial --version
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--version") {
        println!("Mixdial {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if has("--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let demo = has("--demo");
    if has("--background") && !demo {
        eprintln!("mixdial: cannot start in the background: {}", instance::exec_background());
        return ExitCode::FAILURE;
    }
    let shot = args.iter().position(|a| a == "--shot").and_then(|i| args.get(i + 1)).cloned();
    if !demo && shot.is_none() && instance::show_running() {
        return ExitCode::SUCCESS;
    }
    match ui::run(demo, shot) {
        Ok(stay) => {
            if stay {
                eprintln!("mixdial: cannot stay in the background: {}", instance::exec_background());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mixdial: cannot open a window: {e}");
            ExitCode::FAILURE
        }
    }
}

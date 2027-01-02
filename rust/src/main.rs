#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod battery;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod display;
#[cfg(windows)]
mod flyout;
#[cfg(windows)]
mod frosted;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod motion;
#[cfg(windows)]
mod paint;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod remote;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--reset-gamma")
    {
        return if display::reset_gamma() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        };
    }
    match ui::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            ui::show_error(&error.to_string());
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("This TrayMixer build requires Windows.");
    std::process::ExitCode::FAILURE
}

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod discord;
mod engine;
mod events;
mod execution;
mod gui;
mod i18n;
mod protocol;
mod splash;
mod storage;
mod store;
mod system;
mod transport;

use clap::Parser;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Err(error) = gui::run(gui::Args::parse()) {
        rfd::MessageDialog::new()
            .set_title("Pico Keypad could not start")
            .set_description(error.to_string())
            .set_level(rfd::MessageLevel::Error)
            .show();
        return Err(error);
    }
    Ok(())
}

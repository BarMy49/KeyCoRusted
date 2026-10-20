#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod discord;
mod engine;
mod gui;
mod protocol;
mod splash;
mod store;
mod system;

use clap::Parser;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    gui::run(gui::Args::parse())
}

#![cfg_attr(windows, windows_subsystem = "windows")]
//! Steamless Co-op R6. Extract into the game folder, exchange a code once, play.
mod codes;
mod engine;
mod events;
#[cfg(unix)]
mod linux;
mod room;
mod setup;
mod ui;
#[cfg(windows)]
mod windows;

use anyhow::{Context, Result};

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = args.first().and_then(|a| a.to_str()).unwrap_or_default().to_string();
    let result = match mode.as_str() {
        "session" => session(&args),
        #[cfg(unix)]
        "sandbox" => match linux::sandbox(&args[1..]) {
            Ok(code) => std::process::exit(code),
            Err(e) => Err(e),
        },
        #[cfg(windows)]
        "firewall-add" => args.get(1).context("no folder")
            .and_then(|p| windows::firewall_worker(Some(std::path::Path::new(p)))),
        #[cfg(windows)]
        "firewall-remove" => windows::firewall_worker(None),
        "--version" => {
            println!("Steamless Co-op {}", engine::RELEASE);
            Ok(())
        }
        _ => ui::run(),
    };
    if let Err(e) = result {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

fn session(args: &[std::ffi::OsString]) -> Result<()> {
    let plan = args.get(1).and_then(|a| a.to_str()).context("no plan")?;
    engine::run(serde_json::from_str(plan)?)
}

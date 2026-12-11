#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod release_catalog;
mod resources;

#[cfg(windows)]
mod layout_preview;
#[cfg(windows)]
mod preferences;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod window;

use hearclear::Result;
use std::{path::Path, process::ExitCode};

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next() {
        return match (command.to_str(), args.next(), args.next(), args.next()) {
            (Some("--install-radio"), Some(archive), Some(directory), None) => {
                let target = hearclear::configured_resource_directory(Path::new(&directory))?;
                let installed = resources::install_local_archive(Path::new(&archive), &target)?;
                println!("{}", installed.summary());
                Ok(())
            }
            #[cfg(windows)]
            (Some("--download-radio"), Some(directory), None, None) => {
                let directory = Path::new(&directory);
                let root = hearclear::configured_resource_directory(directory)?;
                let catalog = release_catalog::Catalog::check();
                let asset = catalog.get(resources::Pack::Radio).ok_or("上游未提供可校验的电台库。")?;
                resources::fetch(
                    resources::Pack::Radio,
                    asset,
                    &directory.join("HearClear-downloads"),
                    &root,
                    &std::sync::atomic::AtomicBool::new(false),
                    &|status| println!("{status}"),
                )?;
                Ok(())
            }
            _ => Err("Usage: hearclear-setup [--install-radio <zip> <mods directory> | --download-radio <mods directory>]".into()),
        };
    }
    #[cfg(windows)]
    {
        window::open()
    }
    #[cfg(not(windows))]
    Err(
        "The graphical installer runs on Windows. Use --install-radio to test a local archive."
            .into(),
    )
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("HearClear: {error}");
            #[cfg(windows)]
            if std::env::args_os().nth(1).is_none() {
                window::show_error(&error.to_string());
            }
            ExitCode::FAILURE
        }
    }
}

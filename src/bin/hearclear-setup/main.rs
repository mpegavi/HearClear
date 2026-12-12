#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app_update;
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

/// 旁边的 `HearClear-Settings.exe`：新的设置界面。
#[cfg(windows)]
fn settings_window() -> Option<std::path::PathBuf> {
    let sibling = std::env::current_exe()
        .ok()?
        .parent()?
        .join("HearClear-Settings.exe");
    sibling.is_file().then_some(sibling)
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next() {
        if command == "--apply-upgrade" {
            let rest: Vec<std::ffi::OsString> = args.collect();
            let mut package: Option<&Path> = None;
            let mut directory: Option<&Path> = None;
            let mut version: Option<&str> = None;
            let mut index = 0;
            while index < rest.len() {
                let text = rest[index].to_string_lossy().to_string();
                if text == "--version" {
                    version = rest.get(index + 1).and_then(|value| value.to_str());
                    index += 2;
                    continue;
                }
                if package.is_none() {
                    package = Some(Path::new(&rest[index]));
                } else if directory.is_none() {
                    directory = Some(Path::new(&rest[index]));
                }
                index += 1;
            }
            let (Some(package), Some(directory)) = (package, directory) else {
                return Err("Usage: hearclear-setup --apply-upgrade <subtitle-update dir or zip> <mods directory> [--version x.y.z]".into());
            };
            let summary = resources::apply_upgrade(
                package,
                directory,
                version,
                &std::sync::atomic::AtomicBool::new(false),
                &|status| println!("{status}"),
            )?;
            println!("{summary}");
            return Ok(());
        }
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
                let catalog = release_catalog::check(Some(&root));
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
            _ => Err("Usage: hearclear-setup [--install-radio <zip> <mods directory> | --download-radio <mods directory> | --apply-upgrade <package> <mods directory> [--version x.y.z]]".into()),
        };
    }
    #[cfg(windows)]
    {
        // 新的设置界面（Dioxus）就装在旁边。默认把双击交出去，老窗口只当兜底：
        // 设 HEARCLEAR_CLASSIC_SETUP=1 才打开它（装库、看日志、排查用）。
        if std::env::var_os("HEARCLEAR_CLASSIC_SETUP").is_none() {
            if let Some(settings) = settings_window() {
                if std::process::Command::new(&settings).spawn().is_ok() {
                    return Ok(());
                }
            }
        }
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

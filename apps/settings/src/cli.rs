//! 命令行入口：以前这些活在 `HearClear-Setup.exe` 里，现在跟着新界面一起走。
//!
//! 只有三条命令，都是脚本、CI 和更新流程在用的：
//!
//! ```text
//! hearclear-settings --install-radio <zip> <mods 目录>
//! hearclear-settings --download-radio <mods 目录>
//! hearclear-settings --apply-upgrade <增量包或目录> <mods 目录> [--version x.y.z]
//! ```
//!
//! 没有参数就是开界面。命令行的活都在 `hearclear::install` 里，这里只负责
//! 拆参数、把进度打到控制台。

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use hearclear::install;
#[cfg(windows)]
use hearclear::install::Pack;

/// 有参数就走命令行，没参数回 `None`（交给界面）。
pub fn run(args: Vec<String>) -> Option<Result<(), String>> {
    let mut args = args.into_iter();
    let command = args.next()?;
    Some(match command.as_str() {
        "--install-radio" => install_radio(args.next(), args.next()),
        #[cfg(windows)]
        "--download-radio" => download_radio(args.next()),
        #[cfg(not(windows))]
        "--download-radio" => {
            Err("下载电台库要走 Windows 的 curl，这个平台请用 --install-radio。".into())
        }
        "--apply-upgrade" => apply_upgrade(args.collect()),
        "--version" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(format!("不认识的参数 {other}\n{USAGE}")),
    })
}

pub const USAGE: &str = "用法：
  hearclear-settings                                       打开设置界面
  hearclear-settings --install-radio <zip> <mods 目录>      装本地电台库
  hearclear-settings --download-radio <mods 目录>           下载并安装上游电台库
  hearclear-settings --apply-upgrade <包或目录> <mods 目录> [--version x.y.z]
                                                           把增量包应用到警频库";

fn path(value: Option<String>, what: &str) -> Result<PathBuf, String> {
    value
        .map(PathBuf::from)
        .ok_or_else(|| format!("缺少{what}\n{USAGE}"))
}

fn install_radio(archive: Option<String>, directory: Option<String>) -> Result<(), String> {
    let archive = path(archive, " zip 路径")?;
    let directory = path(directory, " mods 目录")?;
    let root = hearclear::configured_resource_directory(&directory).map_err(describe)?;
    let installed = install::install_local_archive(&archive, &root).map_err(describe)?;
    println!("{}", installed.summary());
    Ok(())
}

#[cfg(windows)]
fn download_radio(directory: Option<String>) -> Result<(), String> {
    let directory = path(directory, " mods 目录")?;
    let root = hearclear::configured_resource_directory(&directory).map_err(describe)?;
    let catalog = hearclear::release_catalog::check_catalog(Some(&root));
    let asset = catalog
        .get(Pack::Radio)
        .ok_or("上游未提供可校验的电台库。")?;
    let cancel = AtomicBool::new(false);
    let cache = directory.join("HearClear-downloads");
    let summary = install::fetch(Pack::Radio, asset, &cache, &root, &cancel, &|line| {
        println!("{line}");
    })
    .map_err(describe)?;
    println!("{summary}");
    Ok(())
}

fn apply_upgrade(mut args: Vec<String>) -> Result<(), String> {
    let mut version: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--version" {
            version = args.get(index + 1).cloned();
            index += 2;
            continue;
        }
        positional.push(std::mem::take(&mut args[index]));
        index += 1;
    }
    let mut positional = positional.into_iter();
    let package = path(positional.next(), " 增量包路径")?;
    let directory = path(positional.next(), " mods 目录")?;
    let cancel = AtomicBool::new(false);
    let summary =
        install::apply_upgrade(&package, &directory, version.as_deref(), &cancel, &|line| {
            println!("{line}")
        })
        .map_err(describe)?;
    println!("{summary}");
    Ok(())
}

fn describe(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// 参数是不是「命令行模式」。界面模式下不问这个。
pub fn is_command_line(args: &[String]) -> bool {
    !args.is_empty()
}
